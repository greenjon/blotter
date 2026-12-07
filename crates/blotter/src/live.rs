//! The live side of a show: changing scenes with a crossfade, and cycling
//! through them on a timer.
//!
//! Recalling a scene gives the surfaces its looks straight away, so the
//! editor shows the new state; a copy of the old state is kept while the
//! output fades over to it.

use std::time::{Duration, Instant};

use blotter_core::{Project, SceneId};

/// How long the blackout takes to fade in or out.
const BLACKOUT_FADE: Duration = Duration::from_millis(400);

/// How long a fade waits for sources that are new in the scene (a video
/// starting) to deliver a picture, before fading anyway.
const SOURCE_WAIT: Duration = Duration::from_millis(1500);

pub struct Fade {
    /// The project as it looked before the scene change.
    pub from: Project,
    requested: Instant,
    /// When the fade began: `None` while waiting for new sources.
    started: Option<Instant>,
    duration: Duration,
}

impl Fade {
    /// 0 at the start, 1 when done.
    fn progress(&self, now: Instant) -> f32 {
        match self.started {
            None => 0.0,
            Some(start) => {
                let t = now.saturating_duration_since(start).as_secs_f32()
                    / self.duration.as_secs_f32().max(1e-3);
                t.clamp(0.0, 1.0)
            }
        }
    }
}

pub struct Live {
    /// The scene recalled last.
    pub active_scene: Option<SceneId>,
    pub fade: Option<Fade>,
    /// When the scene last changed (or the show started): the cycle counts
    /// from here.
    last_change: Instant,
    /// The cycle was on at the last tick: turning it on starts its timer.
    cycling: bool,
    rng: u64,
    /// Overall brightness of the output, 0..1.
    pub master: f32,
    pub blackout: bool,
    /// 1 without blackout, 0 with, in between while it fades.
    blackout_gain: f32,
    last_tick: Option<Instant>,
}

impl Live {
    pub fn new(active_scene: Option<SceneId>) -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64);
        Self {
            active_scene,
            fade: None,
            last_change: Instant::now(),
            cycling: false,
            rng: seed | 1,
            master: 1.0,
            blackout: false,
            blackout_gain: 1.0,
            last_tick: None,
        }
    }

    /// Recalls a scene, fading over the project's fade time (or `fade` if
    /// given). Returns false if there is no such scene.
    pub fn recall(
        &mut self,
        project: &mut Project,
        id: SceneId,
        fade: Option<f32>,
        now: Instant,
    ) -> bool {
        let Some(scene) = project.scene(id) else {
            return false;
        };
        let looks = scene.looks.clone();
        // Mid-fade, fade on from whichever side is showing more.
        let from = match self.fade.take() {
            Some(f) if f.progress(now) < 0.5 => f.from,
            _ => project.clone(),
        };
        project.apply_looks(&looks);
        log::info!("scene: {}", scene_name(project, id));
        self.active_scene = Some(id);
        self.last_change = now;
        let seconds = fade.unwrap_or(project.scene_settings.fade);
        if seconds > 0.0 && seconds.is_finite() && from.surfaces != project.surfaces {
            self.fade = Some(Fade {
                from,
                requested: now,
                started: None,
                duration: Duration::from_secs_f32(seconds.min(600.0)),
            });
        }
        true
    }

    /// Recalls the next scene in list order (`step` 1) or the previous one
    /// (`step` -1), wrapping around.
    pub fn step(&mut self, project: &mut Project, step: isize, now: Instant) -> bool {
        let n = project.scenes.len();
        if n == 0 {
            return false;
        }
        let current = self
            .active_scene
            .and_then(|id| project.scenes.iter().position(|s| s.id == id));
        let next = match current {
            Some(i) => (i as isize + step).rem_euclid(n as isize) as usize,
            None if step < 0 => n - 1,
            None => 0,
        };
        let id = project.scenes[next].id;
        self.recall(project, id, None, now)
    }

    /// The fade to draw, if one is running: the old state and how far the
    /// fade has got.
    pub fn fading(&self, now: Instant) -> Option<(&Project, f32)> {
        let f = self.fade.as_ref()?;
        Some((&f.from, f.progress(now)))
    }

    /// Moves fades and the cycle on. `ready` says whether every source the
    /// project shows has a picture (or has failed). Returns true if the
    /// project's looks changed.
    pub fn tick(&mut self, project: &mut Project, now: Instant, ready: bool) -> bool {
        let dt = self
            .last_tick
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        self.last_tick = Some(now);
        let target = if self.blackout { 0.0 } else { 1.0 };
        let step = dt / BLACKOUT_FADE.as_secs_f32();
        self.blackout_gain = if self.blackout_gain < target {
            (self.blackout_gain + step).min(target)
        } else {
            (self.blackout_gain - step).max(target)
        };
        if let Some(f) = &mut self.fade {
            if f.started.is_none() && (ready || now - f.requested >= SOURCE_WAIT) {
                f.started = Some(now);
            }
            if f.progress(now) >= 1.0 {
                self.fade = None;
            }
        }
        let cycling = self.cycle_due(project).is_some();
        if cycling && !self.cycling {
            self.last_change = now;
        }
        self.cycling = cycling;
        match self.cycle_due(project) {
            Some(due) if now >= due => match self.next_in_cycle(project) {
                Some(id) => self.recall(project, id, None, now),
                None => {
                    self.last_change = now;
                    false
                }
            },
            _ => false,
        }
    }

    /// When the cycle will change scene, if it is on.
    pub fn cycle_due(&self, project: &Project) -> Option<Instant> {
        let settings = &project.scene_settings;
        (settings.cycle && project.scenes.iter().any(|s| s.in_cycle))
            .then(|| self.last_change + Duration::from_secs_f32(settings.hold.max(0.1)))
    }

    /// When the event loop should wake for the live state: now while a fade
    /// runs, otherwise at the next cycle change.
    pub fn wake_at(&self, project: &Project, now: Instant) -> Option<Instant> {
        if self.fade.is_some() || self.blackout_gain != if self.blackout { 0.0 } else { 1.0 } {
            return Some(now);
        }
        self.cycle_due(project)
    }

    /// How bright the output is: master level and blackout together.
    pub fn level(&self) -> f32 {
        (self.master * self.blackout_gain).clamp(0.0, 1.0)
    }

    fn next_in_cycle(&mut self, project: &Project) -> Option<SceneId> {
        let candidates: Vec<SceneId> = project
            .scenes
            .iter()
            .filter(|s| s.in_cycle)
            .map(|s| s.id)
            .collect();
        let current = self
            .active_scene
            .and_then(|id| candidates.iter().position(|&c| c == id));
        if project.scene_settings.shuffle && candidates.len() > 1 {
            // Any scene but the current one.
            let others = candidates.len() - usize::from(current.is_some());
            let mut pick = (self.random() % others as u64) as usize;
            if current.is_some_and(|c| pick >= c) {
                pick += 1;
            }
            return candidates.get(pick).copied();
        }
        let next = current.map_or(0, |i| (i + 1) % candidates.len());
        candidates.get(next).copied()
    }

    /// xorshift64: plenty for picking scenes.
    fn random(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }
}

fn scene_name(project: &Project, id: SceneId) -> String {
    project
        .scene(id)
        .map_or_else(|| format!("#{}", id.0), |s| s.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use blotter_core::{Scene, Source};

    fn project_with_scenes() -> Project {
        let mut p = Project::with_default_surface();
        for (i, source) in [
            Source::Grid,
            Source::TestPattern,
            Source::Solid { color: [255, 0, 0] },
        ]
        .into_iter()
        .enumerate()
        {
            p.surfaces[0].source = source;
            let id = p.allocate_scene_id();
            p.scenes.push(Scene::capture(id, format!("S{i}"), &p));
        }
        p
    }

    #[test]
    fn recall_fades_then_finishes() {
        let mut p = project_with_scenes();
        let mut live = Live::new(None);
        let t0 = Instant::now();
        let first = p.scenes[0].id;
        assert!(live.recall(&mut p, first, Some(1.0), t0));
        assert_eq!(p.surfaces[0].source, Source::Grid);
        let (from, t) = live.fading(t0).unwrap();
        assert_eq!(
            from.surfaces[0].source,
            Source::Solid { color: [255, 0, 0] }
        );
        assert_eq!(t, 0.0);
        // Waits for sources, then runs.
        live.tick(&mut p, t0, true);
        let half = t0 + Duration::from_millis(500);
        assert!((live.fading(half).unwrap().1 - 0.5).abs() < 0.01);
        live.tick(&mut p, t0 + Duration::from_secs(2), true);
        assert!(live.fading(t0).is_none());
    }

    #[test]
    fn steps_and_cycles_in_order() {
        let mut p = project_with_scenes();
        p.scene_settings.cycle = true;
        p.scene_settings.hold = 10.0;
        p.scene_settings.fade = 0.0;
        let mut live = Live::new(None);
        let t0 = Instant::now();
        live.tick(&mut p, t0, true);
        assert!(live.step(&mut p, -1, t0));
        assert_eq!(live.active_scene, Some(p.scenes[2].id));
        assert!(!live.tick(&mut p, t0 + Duration::from_secs(5), true));
        assert!(live.tick(&mut p, t0 + Duration::from_secs(10), true));
        assert_eq!(live.active_scene, Some(p.scenes[0].id));
        assert_eq!(p.surfaces[0].source, Source::Grid);
    }

    #[test]
    fn shuffle_never_repeats() {
        let mut p = project_with_scenes();
        p.scene_settings.shuffle = true;
        let mut live = Live::new(Some(p.scenes[1].id));
        for _ in 0..50 {
            let next = live.next_in_cycle(&p).unwrap();
            assert_ne!(Some(next), live.active_scene);
            live.active_scene = Some(next);
        }
    }
}
