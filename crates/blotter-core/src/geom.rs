use serde::{Deserialize, Serialize};

/// A 2D point or vector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        self + (other - self) * t
    }
}

impl std::ops::Add for Vec2 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y)
    }
}

impl std::ops::Sub for Vec2 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }
}

impl std::ops::Mul<f32> for Vec2 {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self::new(self.x * k, self.y * k)
    }
}

/// A projective map of the plane, stored as a 3x3 matrix in column-major
/// order (the layout `glUniformMatrix3fv` expects without transposing).
///
/// Maps `(u, v)` to `((a u + b v + c) / w, (d u + e v + f) / w)`, where
/// `w = g u + h v + 1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography(pub [f32; 9]);

impl Homography {
    /// The map that sends the unit square's corners `(0,0), (1,0), (1,1), (0,1)`
    /// to `quad[0..4]`, in that order. Returns `None` if the quad is degenerate
    /// or not convex: a folded quad sends part of the square through infinity,
    /// which would draw garbage across the whole output.
    ///
    /// Uses Heckbert's closed form ("Fundamentals of Texture Mapping and Image
    /// Warping", 1989), computed in f64.
    pub fn unit_square_to_quad(quad: [Vec2; 4]) -> Option<Self> {
        if !is_convex_quad(quad) {
            return None;
        }
        let [x0, x1, x2, x3] = quad.map(|p| f64::from(p.x));
        let [y0, y1, y2, y3] = quad.map(|p| f64::from(p.y));

        let dx1 = x1 - x2;
        let dx2 = x3 - x2;
        let dx3 = x0 - x1 + x2 - x3;
        let dy1 = y1 - y2;
        let dy2 = y3 - y2;
        let dy3 = y0 - y1 + y2 - y3;

        let det = dx1 * dy2 - dx2 * dy1;
        if det.abs() < 1e-12 {
            return None;
        }
        let g = (dx3 * dy2 - dx2 * dy3) / det;
        let h = (dx1 * dy3 - dx3 * dy1) / det;

        let a = x1 - x0 + g * x1;
        let b = x3 - x0 + h * x3;
        let c = x0;
        let d = y1 - y0 + g * y1;
        let e = y3 - y0 + h * y3;
        let f = y0;

        let m = [a, d, g, b, e, h, c, f, 1.0].map(|v| v as f32);
        m.iter().all(|v| v.is_finite()).then_some(Self(m))
    }

    /// The inverse map, or `None` if the matrix is singular.
    pub fn inverse(&self) -> Option<Self> {
        // Column-major: element (row r, column c) is m[c * 3 + r].
        let m = self.0.map(f64::from);
        let e = |r: usize, c: usize| m[c * 3 + r];
        let cof = |r0, r1, c0, c1| e(r0, c0) * e(r1, c1) - e(r0, c1) * e(r1, c0);
        // Adjugate (transpose of the cofactor matrix), column-major.
        let adj = [
            cof(1, 2, 1, 2),
            -cof(1, 2, 0, 2),
            cof(1, 2, 0, 1),
            -cof(0, 2, 1, 2),
            cof(0, 2, 0, 2),
            -cof(0, 2, 0, 1),
            cof(0, 1, 1, 2),
            -cof(0, 1, 0, 2),
            cof(0, 1, 0, 1),
        ];
        let det = e(0, 0) * adj[0] + e(0, 1) * adj[1] + e(0, 2) * adj[2];
        if det.abs() < 1e-12 {
            return None;
        }
        let inv = adj.map(|v| (v / det) as f32);
        inv.iter().all(|v| v.is_finite()).then_some(Self(inv))
    }

    /// Applies the map to a point. Returns `None` where the map goes to infinity.
    pub fn apply(&self, p: Vec2) -> Option<Vec2> {
        let m = &self.0;
        let x = m[0] * p.x + m[3] * p.y + m[6];
        let y = m[1] * p.x + m[4] * p.y + m[7];
        let w = m[2] * p.x + m[5] * p.y + m[8];
        (w.abs() > f32::EPSILON).then(|| Vec2::new(x / w, y / w))
    }

    /// Whether `p` lies safely on the near side of the map's vanishing line.
    /// Geometry that reaches past it wraps through infinity when drawn. For a
    /// map from [`Self::unit_square_to_quad`], `w` is 1 at the first corner
    /// and positive across the whole square.
    pub fn in_front(&self, p: Vec2) -> bool {
        let m = &self.0;
        m[2] * p.x + m[5] * p.y + m[8] > 0.05
    }
}

/// Whether the quad's corners, in order, turn the same way at every corner
/// (either way round: a mirrored surface is fine) with no corner flat or
/// doubled up.
pub fn is_convex_quad(quad: [Vec2; 4]) -> bool {
    let p = quad.map(|v| (f64::from(v.x), f64::from(v.y)));
    if p.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return false;
    }
    let turns: [f64; 4] = std::array::from_fn(|i| {
        let (a, b, c) = (p[i], p[(i + 1) % 4], p[(i + 2) % 4]);
        (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0)
    });
    // Relative to the quad's size, so the test doesn't depend on units.
    let scale = turns.iter().map(|t| t.abs()).fold(0.0, f64::max);
    let eps = scale * 1e-4;
    scale > 1e-12 && (turns.iter().all(|&t| t > eps) || turns.iter().all(|&t| t < -eps))
}

/// Where corner `corner` of `quad`, dragged towards `target`, should go:
/// `target` itself if the quad stays convex, otherwise the last convex point
/// on the way there, so a drag stops at the fold. A quad that is already
/// folded (from an old file) moves freely.
pub fn constrain_quad_corner(quad: [Vec2; 4], corner: usize, target: Vec2) -> Vec2 {
    let with = |pos: Vec2| {
        let mut q = quad;
        q[corner] = pos;
        is_convex_quad(q)
    };
    let Some(&from) = quad.get(corner) else {
        return target;
    };
    if with(target) || !with(from) {
        return target;
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if with(from.lerp(target, mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    from.lerp(target, lo)
}

/// Clamps a point into the unit square; non-finite coordinates become 0.5.
pub fn clamp_unit(p: Vec2) -> Vec2 {
    let c = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.5
        }
    };
    Vec2::new(c(p.x), c(p.y))
}

/// The unit square's corners, in surface corner order.
pub const UNIT_SQUARE: [Vec2; 4] = [
    Vec2::new(0.0, 0.0),
    Vec2::new(1.0, 0.0),
    Vec2::new(1.0, 1.0),
    Vec2::new(0.0, 1.0),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4
    }

    const UNIT: [Vec2; 4] = [
        Vec2::new(0.0, 0.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(0.0, 1.0),
    ];

    #[test]
    fn identity_for_unit_square() {
        let h = Homography::unit_square_to_quad(UNIT).unwrap();
        for p in UNIT {
            assert!(close(h.apply(p).unwrap(), p));
        }
    }

    #[test]
    fn corners_map_to_quad() {
        let quad = [
            Vec2::new(-0.8, 0.7),
            Vec2::new(0.6, 0.9),
            Vec2::new(0.9, -0.5),
            Vec2::new(-0.7, -0.8),
        ];
        let h = Homography::unit_square_to_quad(quad).unwrap();
        for (src, dst) in UNIT.iter().zip(quad) {
            assert!(close(h.apply(*src).unwrap(), dst), "{src:?} -> {dst:?}");
        }
    }

    #[test]
    fn centre_maps_to_diagonal_intersection() {
        // A trapezoid: the image of the square's centre is where the diagonals cross,
        // not the average of the corners. That is what makes the warp perspective-correct.
        let quad = [
            Vec2::new(0.0, 0.0),
            Vec2::new(4.0, 0.0),
            Vec2::new(3.0, 2.0),
            Vec2::new(1.0, 2.0),
        ];
        let h = Homography::unit_square_to_quad(quad).unwrap();
        // Diagonals (0,0)-(3,2) and (4,0)-(1,2) cross at (2, 4/3).
        assert!(close(
            h.apply(Vec2::new(0.5, 0.5)).unwrap(),
            Vec2::new(2.0, 4.0 / 3.0)
        ));
    }

    #[test]
    fn inverse_round_trips() {
        let quad = [
            Vec2::new(-0.8, 0.7),
            Vec2::new(0.6, 0.9),
            Vec2::new(0.9, -0.5),
            Vec2::new(-0.7, -0.8),
        ];
        let h = Homography::unit_square_to_quad(quad).unwrap();
        let inv = h.inverse().unwrap();
        for p in [
            Vec2::new(0.25, 0.75),
            Vec2::new(0.9, 0.1),
            Vec2::new(0.5, 0.5),
        ] {
            assert!(close(inv.apply(h.apply(p).unwrap()).unwrap(), p), "{p:?}");
        }
    }

    #[test]
    fn degenerate_quad_is_rejected() {
        let p = Vec2::new(0.3, 0.3);
        assert!(Homography::unit_square_to_quad([p; 4]).is_none());
    }

    #[test]
    fn convexity() {
        assert!(is_convex_quad(UNIT));
        let mut mirrored = UNIT;
        mirrored.swap(1, 3);
        assert!(is_convex_quad(mirrored));
        // A corner pulled inside (dart) and across (bow-tie).
        let mut dart = UNIT;
        dart[2] = Vec2::new(0.4, 0.4);
        assert!(!is_convex_quad(dart));
        assert!(Homography::unit_square_to_quad(dart).is_none());
        let mut bowtie = UNIT;
        bowtie.swap(2, 3);
        assert!(!is_convex_quad(bowtie));
        let mut flat = UNIT;
        flat[2] = Vec2::new(0.5, 0.5);
        assert!(!is_convex_quad(flat));
    }
}
