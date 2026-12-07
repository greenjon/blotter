//! Moving, scaling, rotating and keystoning several surfaces together.
//!
//! The group gets a frame: at first the bounding box of its surfaces'
//! corners. Moving the frame's corners maps the old frame onto the new one
//! with a perspective transform, which is applied to every surface's
//! corners. A surface is drawn through the perspective map of its corners,
//! and two perspective maps make another, so the result is exact: the
//! group behaves as one picture, mesh bends and masks included.

use blotter_core::{Homography, SurfaceId, Vec2, is_convex_quad};

pub(crate) type Corners = Vec<(SurfaceId, [Vec2; 4])>;

/// The frame of a group, and the corners its surfaces had when it was set.
/// If the surfaces move some other way (undo, a single corner), the frame
/// goes back to their bounding box.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub members: Corners,
    pub quad: [Vec2; 4],
}

/// A drag of the frame in progress.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drag {
    pub start: Frame,
    /// Where the pointer was when it started, in output coordinates.
    pub grab: Vec2,
}

/// The bounding box of the surfaces' corners, clockwise from top-left.
pub(crate) fn bounding_quad(members: &Corners) -> Option<[Vec2; 4]> {
    let mut points = members.iter().flat_map(|(_, c)| c.iter().copied());
    let first = points.next()?;
    let (mut min, mut max) = (first, first);
    for p in points {
        min = Vec2::new(min.x.min(p.x), min.y.min(p.y));
        max = Vec2::new(max.x.max(p.x), max.y.max(p.y));
    }
    Some([
        Vec2::new(min.x, min.y),
        Vec2::new(max.x, min.y),
        Vec2::new(max.x, max.y),
        Vec2::new(min.x, max.y),
    ])
}

/// The surfaces' corners after their frame moves from `from` to `to`, or
/// `None` if that would fold the frame or any surface.
pub(crate) fn transform(members: &Corners, from: [Vec2; 4], to: [Vec2; 4]) -> Option<Corners> {
    if !is_convex_quad(to) {
        return None;
    }
    let inverse = Homography::unit_square_to_quad(from)?.inverse()?;
    let forward = Homography::unit_square_to_quad(to)?;
    members
        .iter()
        .map(|&(id, corners)| {
            let mut out = [Vec2::default(); 4];
            for (o, c) in out.iter_mut().zip(corners) {
                *o = forward.apply(inverse.apply(c)?)?;
            }
            is_convex_quad(out).then_some((id, out))
        })
        .collect()
}

/// `quad` turned and scaled about its centre so that `from` lands on `to`.
pub(crate) fn rotate_scale(quad: [Vec2; 4], from: Vec2, to: Vec2) -> [Vec2; 4] {
    let c = quad.iter().fold(Vec2::default(), |a, &p| a + p) * 0.25;
    let (a, b) = (from - c, to - c);
    let len2 = a.x * a.x + a.y * a.y;
    if len2 < 1e-12 {
        return quad;
    }
    // b = k·R·a as a complex multiplication: (b / a).
    let (re, im) = (
        (b.x * a.x + b.y * a.y) / len2,
        (b.y * a.x - b.x * a.y) / len2,
    );
    quad.map(|p| {
        let d = p - c;
        c + Vec2::new(d.x * re - d.y * im, d.x * im + d.y * re)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4
    }

    fn members() -> Corners {
        vec![
            (
                SurfaceId(0),
                [(0.1, 0.1), (0.3, 0.1), (0.3, 0.3), (0.1, 0.3)].map(|(x, y)| Vec2::new(x, y)),
            ),
            (
                SurfaceId(1),
                [(0.5, 0.4), (0.7, 0.4), (0.7, 0.6), (0.5, 0.6)].map(|(x, y)| Vec2::new(x, y)),
            ),
        ]
    }

    #[test]
    fn moving_the_frame_moves_everything() {
        let m = members();
        let frame = bounding_quad(&m).unwrap();
        assert!(close(frame[0], Vec2::new(0.1, 0.1)));
        assert!(close(frame[2], Vec2::new(0.7, 0.6)));
        let d = Vec2::new(0.05, -0.02);
        let moved = transform(&m, frame, frame.map(|p| p + d)).unwrap();
        for ((_, before), (_, after)) in m.iter().zip(&moved) {
            for (b, a) in before.iter().zip(after) {
                assert!(close(*b + d, *a));
            }
        }
        // Moving one frame corner keeps the opposite one fixed.
        let mut pinned = frame;
        pinned[2] = Vec2::new(0.8, 0.7);
        let warped = transform(&m, frame, pinned).unwrap();
        assert!(close(warped[0].1[0], m[0].1[0]));
        // Folding the frame is refused.
        let mut folded = frame;
        folded[2] = Vec2::new(0.0, 0.0);
        assert!(transform(&m, frame, folded).is_none());
    }

    #[test]
    fn rotates_about_the_centre() {
        let sq = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(x, y)| Vec2::new(x, y));
        // Drag the top-right corner a quarter turn clockwise (y is down).
        let turned = rotate_scale(sq, sq[1], Vec2::new(1.0, 1.0));
        assert!(close(turned[0], Vec2::new(1.0, 0.0)));
        assert!(close(turned[1], Vec2::new(1.0, 1.0)));
        assert!(close(turned[2], Vec2::new(0.0, 1.0)));
    }
}
