//! Precise placement: snapping while dragging, and nudging with the arrow
//! keys.

use blotter_core::{Command, Surface, Vec2};
use egui::Pos2;

/// A handle of the selected surface that the arrow keys move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Handle {
    Corner(usize),
    MeshPoint(usize),
    MaskPoint { mask: usize, point: usize },
    InputCorner(usize),
}

/// How close (in screen points) a dragged handle must come to snap.
pub(crate) const SNAP_DISTANCE: f32 = 10.0;

/// Snaps `p` to the nearest of `points` within [`SNAP_DISTANCE`], or failing
/// that each axis to the nearest of `xs` and `ys`. Returns the result and
/// whether anything snapped.
pub(crate) fn snap(p: Pos2, points: &[Pos2], xs: &[f32], ys: &[f32]) -> (Pos2, bool) {
    let nearest_point = points
        .iter()
        .filter(|q| q.distance(p) <= SNAP_DISTANCE)
        .min_by(|a, b| a.distance(p).total_cmp(&b.distance(p)));
    if let Some(&q) = nearest_point {
        return (q, true);
    }
    let near = |v: f32, list: &[f32]| {
        list.iter()
            .copied()
            .filter(|c| (c - v).abs() <= SNAP_DISTANCE)
            .min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()))
    };
    let (x, y) = (near(p.x, xs), near(p.y, ys));
    (
        Pos2::new(x.unwrap_or(p.x), y.unwrap_or(p.y)),
        x.is_some() || y.is_some(),
    )
}

/// The command that moves `handle` of `s` by `delta`: in normalised output
/// coordinates, or source coordinates for the input region. With no handle
/// the whole surface moves (or, when `input` is set, its input region).
/// `None` if it can't move there.
pub(crate) fn nudge(
    s: &Surface,
    handle: Option<Handle>,
    input: bool,
    delta: Vec2,
) -> Option<Command> {
    let id = s.id;
    let cmd = match handle {
        None if input => Command::SetInput {
            id,
            input: crate::shift_inside_unit(s.input, delta),
        },
        None => Command::SetCorners {
            id,
            corners: s.corners.map(|c| c + delta),
        },
        Some(Handle::Corner(corner)) => Command::SetCorner {
            id,
            corner,
            pos: s.constrain_corner(corner, *s.corners.get(corner)? + delta),
        },
        Some(Handle::InputCorner(corner)) => Command::SetInputCorner {
            id,
            corner,
            pos: s.constrain_input_corner(corner, *s.input.get(corner)? + delta),
        },
        Some(Handle::MeshPoint(index)) => {
            if s.mesh.is_corner(index) {
                return None; // Fixed: the surface's corners move them.
            }
            let h = s.homography()?;
            let on_output = h.apply(*s.mesh.points().get(index)?)?;
            let local = h.inverse()?.apply(on_output + delta)?;
            if !h.in_front(local) {
                return None;
            }
            Command::SetMeshPoint {
                id,
                index,
                pos: local,
            }
        }
        Some(Handle::MaskPoint { mask, point }) => {
            let h = s.homography()?;
            let uv = *s.masks.get(mask)?.points().get(point)?;
            let on_output = h.apply(s.mesh.eval(uv.x, uv.y))?;
            let local = h.inverse()?.apply(on_output + delta)?;
            Command::SetMaskPoint {
                id,
                mask,
                point,
                pos: s.mesh.invert(local)?,
            }
        }
    };
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blotter_core::Project;

    #[test]
    fn snaps_to_points_then_axes() {
        let points = [Pos2::new(100.0, 100.0)];
        let (xs, ys) = ([0.0, 200.0], [0.0, 200.0]);
        assert_eq!(
            snap(Pos2::new(105.0, 96.0), &points, &xs, &ys),
            (Pos2::new(100.0, 100.0), true)
        );
        assert_eq!(
            snap(Pos2::new(195.0, 50.0), &points, &xs, &ys),
            (Pos2::new(200.0, 50.0), true)
        );
        assert!(!snap(Pos2::new(50.0, 50.0), &points, &xs, &ys).1);
    }

    #[test]
    fn nudges_handles_and_surfaces() {
        let p = Project::with_default_surface();
        let s = &p.surfaces[0];
        let d = Vec2::new(0.01, 0.0);
        let Some(Command::SetCorners { corners, .. }) = nudge(s, None, false, d) else {
            panic!("whole-surface nudge");
        };
        assert_eq!(corners[0], s.corners[0] + d);
        let Some(Command::SetCorner { pos, .. }) = nudge(s, Some(Handle::Corner(2)), false, d)
        else {
            panic!("corner nudge");
        };
        assert_eq!(pos, s.corners[2] + d);
        assert!(
            nudge(s, Some(Handle::MeshPoint(0)), false, d).is_none(),
            "mesh corners are fixed"
        );
    }
}
