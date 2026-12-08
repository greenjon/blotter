//! The egui editor. It reads the [`Project`] and returns [`EditorAction`]s;
//! it never changes the project or touches GL state itself.

use blotter_core::{
    BlendMode, ColorAdjust, Command, ControlAction, DEFAULT_OSC_PORT, DEFAULT_REMOTE_PORT,
    Homography, Interpolation, MAX_FEATHER, MAX_POINTS, Mask, MaskMode, Mesh, Playback, Project,
    SceneId, SceneSettings, Source, Surface, SurfaceId, UNIT_SQUARE, Vec2, WhenLost,
};
use egui::{Color32, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Sense, Stroke};

mod group;
mod nudge;
use nudge::{Handle, snap};

/// What the editor wants done this frame, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum EditorAction {
    /// Apply as a new undo step.
    Apply(Command),
    /// Apply as the continuation of an ongoing gesture (drag, slider, typing).
    Continue(Command),
    Undo,
    Redo,
    /// Open the fullscreen output window on the monitor with this index.
    OpenOutput(usize),
    CloseOutput,
    /// Replace the project with an empty one (already confirmed if dirty).
    New,
    /// Ask for a project file to open (already confirmed if dirty).
    Open,
    Save,
    SaveAs,
    /// Ask for a media file to show on this surface, as its source or as
    /// what it shows while that is lost.
    ChooseFile(SurfaceId, MediaKind, SourceSlot),
    /// Enter (`true`) or leave show mode (already confirmed).
    SetShowMode(bool),
    /// Change to this scene, with the project's fade.
    RecallScene(SceneId),
    /// Change to the next scene in the list (1) or the previous one (-1).
    StepScene(isize),
    /// Set the master level, 0..1.
    SetMaster(f32),
    SetBlackout(bool),
    /// Bind the next MIDI control that moves to this action; `None` stops
    /// waiting.
    LearnMidi(Option<ControlAction>),
    /// Restart every video from its start point, together.
    RestartVideos,
    /// Start Blotter at login (and restart it after a crash), or not.
    SetAutostart(bool),
}

/// Which of a surface's sources is being chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceSlot {
    /// What it shows.
    Main,
    /// What it shows while the main source is lost.
    Fallback,
}

impl SourceSlot {
    /// The command that makes `source` this slot's source.
    pub fn command(self, id: SurfaceId, source: Source) -> Command {
        match self {
            Self::Main => Command::SetSource { id, source },
            Self::Fallback => Command::SetWhenLost {
                id,
                when_lost: WhenLost::Show(source),
            },
        }
    }
}

/// Whether a source is delivering pictures.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceStatus {
    /// Built in, or delivering pictures.
    Live,
    /// Opening: no picture yet.
    Starting,
    /// Missing, failed or gone away, and why. The surface shows what its
    /// "when lost" setting says.
    Lost(String),
}

/// The kinds of media file a surface can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// A selectable live video source.
pub struct SourceChoice {
    /// Identifier stored in the project (PipeWire: `node.name`; cameras:
    /// the platform's camera id).
    pub name: String,
    pub description: String,
}

/// Read-only facts the host shows in the editor.
pub struct EditorInfo<'a> {
    pub can_undo: bool,
    pub can_redo: bool,
    /// Shown at the bottom of the side panel, e.g. the GL version.
    pub status: &'a str,
    pub pipewire_sources: &'a [SourceChoice],
    /// Cameras and capture cards (Android, Windows, macOS).
    pub camera_sources: &'a [SourceChoice],
    /// Names of the connected monitors, by index.
    pub monitors: &'a [String],
    /// The monitor the output window is open on, if it is open.
    pub output_monitor: Option<usize>,
    /// The output's size in pixels (or a typical one while it is closed).
    /// The preview keeps its aspect ratio, and nudges move by its pixels.
    pub output_size: [f32; 2],
    /// File name of the project, or "Untitled".
    pub project_name: &'a str,
    /// The project has changes that are not saved to its file.
    pub dirty: bool,
    /// A message for the user, such as a failed save.
    pub notice: Option<&'a str>,
    /// Whether a source is delivering pictures, and if not, why.
    pub source_status: &'a dyn Fn(&Source) -> SourceStatus,
    /// Width and height in pixels of a source's image, if it has one yet.
    pub source_size: &'a dyn Fn(&Source) -> Option<[f32; 2]>,
    /// Show mode: the mapping can't be edited, only how surfaces look.
    pub show_mode: bool,
    /// The scene recalled last.
    pub active_scene: Option<SceneId>,
    /// Seconds until the automatic cycle changes scene, while it is on.
    pub next_scene_in: Option<f32>,
    pub master: f32,
    pub blackout: bool,
    /// Whether OSC is listening, or why not.
    pub osc_status: Option<&'a str>,
    /// The MIDI inputs being listened to.
    pub midi_ports: &'a [String],
    /// The action waiting for a MIDI control to be moved.
    pub learning: Option<&'a ControlAction>,
    /// Blotter starts at login; `None` where that isn't supported.
    pub autostart: Option<bool>,
    /// Why the phone remote isn't serving, if it should be.
    pub remote_status: Option<&'a str>,
    /// Links that open the phone remote, one per network address.
    pub remote_urls: &'a [String],
    /// Where the output goes, when the platform decides that itself
    /// (Android: the second display); replaces the monitor controls.
    pub output_note: Option<&'a str>,
}

/// An action waiting for "discard unsaved changes?" confirmation.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    New,
    Open,
}

/// Leaving show mode is confirmed, so a stray click can't expose the mapping.
const EXIT_SHOW_TEXT: &str =
    "The mapping can be edited again, and editing aids may show on the projector.";

#[derive(Default)]
pub struct Editor {
    /// The phone remote link last drawn as a QR code, and its modules
    /// (`true` = dark), side length in modules.
    qr: Option<(String, Vec<bool>, usize)>,
    /// Which of the remote's links (one per network address) is shown.
    remote_url_choice: usize,
    selected: Option<SurfaceId>,
    monitor_choice: usize,
    confirm: Option<Pending>,
    edit_mode: EditMode,
    /// Index of the selected mask on the selected surface.
    selected_mask: usize,
    /// The handle the arrow keys move: the last one clicked or dragged.
    active: Option<(SurfaceId, Handle)>,
    /// Zoom and pan of the preview: of the output, and of the source in
    /// Input mode.
    views: [View; 2],
    /// A middle-button drag is panning the preview.
    panning: bool,
    /// Draw surface outlines on the projector. Deliberately not saved: after
    /// a restart in the middle of a show, the output is clean.
    projector_outlines: bool,
    /// While a drag that started inside the selected input region moves it:
    /// the region and pointer position when the drag started. Decided at
    /// the start, since the region moves away from the press point.
    moving_input: Option<([Vec2; 4], Pos2)>,
    /// Show mode, as last reported by the host.
    show_mode: bool,
    confirm_exit_show: bool,
    /// The action to bind when learning a MIDI control.
    learn_choice: Option<ControlAction>,
    /// Surfaces selected along with `selected` (Ctrl/⌘-click in the list),
    /// to transform together.
    group: std::collections::BTreeSet<SurfaceId>,
    group_frame: Option<group::Frame>,
    group_drag: Option<group::Drag>,
}

/// Where the host draws the preview: the visible area, and where the whole
/// output (or source, in Input mode) lies, which zoom and pan can make larger
/// than the visible area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preview {
    pub clip: Rect,
    pub canvas: Rect,
}

/// Zoom and pan of the preview, relative to fitting it in the panel.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    zoom: f32,
    pan: egui::Vec2,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
        }
    }
}

const ZOOM_RANGE: std::ops::RangeInclusive<f32> = 0.25..=32.0;

/// Which handles the selected surface shows besides its corners.
#[derive(Clone, Copy, Default, PartialEq)]
enum EditMode {
    #[default]
    Mesh,
    Masks,
    /// Choose the region of the source the surface shows. The preview then
    /// shows the whole source instead of the output.
    Input,
}

const HANDLE_RADIUS: f32 = 7.0;
const POINT_RADIUS: f32 = 5.0;

impl Editor {
    /// The selected surface, if any.
    pub fn selected(&self) -> Option<SurfaceId> {
        self.selected
    }

    /// Whether the host should draw surface outlines on the output.
    pub fn projector_outlines(&self) -> bool {
        self.projector_outlines && !self.show_mode
    }

    /// The surface whose whole source the host should draw in the preview
    /// instead of the output, while its input region is being edited.
    pub fn showing_source(&self, project: &Project) -> Option<SurfaceId> {
        let id = self.selected?;
        (!self.show_mode && self.edit_mode == EditMode::Input && project.surface(id).is_some())
            .then_some(id)
    }

    /// Builds the editor UI. Returns the actions to apply and where (in egui
    /// points) the host should draw the output preview, or the source (see
    /// [`Self::showing_source`]).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        info: &EditorInfo,
    ) -> (Vec<EditorAction>, Preview) {
        let mut actions = Vec::new();
        self.show_mode = info.show_mode;
        if self.show_mode {
            self.active = None;
        }

        if self.selected.and_then(|id| project.surface(id)).is_none() {
            self.selected = project.surfaces.last().map(|s| s.id);
        }
        let selected = self.selected;
        self.group
            .retain(|&id| Some(id) != selected && project.surface(id).is_some());

        let mut file_requests = Vec::new();
        shortcuts(ui.ctx(), self.show_mode, &mut actions, &mut file_requests);
        scene_keys(ui.ctx(), project, info, &mut actions);

        egui::Panel::left("surfaces")
            .resizable(true)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    file_bar(ui, info, &mut file_requests);
                    self.show_mode_bar(ui, &mut actions);
                    ui.separator();
                    level_controls(ui, info, &mut actions);
                    ui.separator();
                    self.side_panel(ui, project, info, &mut actions);
                });
            });

        for request in file_requests {
            match request {
                EditorAction::New if info.dirty => self.confirm = Some(Pending::New),
                EditorAction::Open if info.dirty => self.confirm = Some(Pending::Open),
                other => actions.push(other),
            }
        }
        self.confirm_dialog(ui, &mut actions);
        self.confirm_exit_show_dialog(ui, &mut actions);

        let preview = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                let source = self
                    .showing_source(project)
                    .and_then(|id| project.surface(id))
                    .map(|s| s.source.clone());
                let aspect = match &source {
                    Some(source) => (info.source_size)(source).map_or(16.0 / 9.0, |[w, h]| w / h),
                    None => info.output_size[0] / info.output_size[1],
                };
                let clip = ui.max_rect().shrink(8.0);
                let fit = fit_aspect(clip, aspect);
                let which = usize::from(source.is_some());
                self.zoom_and_pan(ui, clip, fit, which);
                let view = self.views[which];
                let rect = Rect::from_center_size(fit.center() + view.pan, fit.size() * view.zoom);
                ui.set_clip_rect(clip);
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, Color32::from_gray(70)),
                    egui::StrokeKind::Outside,
                );
                match source {
                    Some(source) => self.input_handles(ui, rect, project, &source, &mut actions),
                    None if !self.show_mode => self.handles(ui, rect, project, &mut actions),
                    None => {}
                }
                self.view_controls(ui, clip, which);
                Preview { clip, canvas: rect }
            })
            .inner;

        self.keyboard_nudge(ui.ctx(), project, info, &mut actions);
        (actions, preview)
    }

    /// Ctrl+scroll or pinch zooms around the pointer; scrolling or dragging
    /// with the middle button pans.
    fn zoom_and_pan(&mut self, ui: &egui::Ui, clip: Rect, fit: Rect, which: usize) {
        let over = ui.rect_contains_pointer(clip);
        let (pointer, zoom, scroll, middle_pressed, middle_down, delta) = ui.input(|i| {
            (
                i.pointer.hover_pos(),
                i.zoom_delta(),
                i.smooth_scroll_delta,
                i.pointer.button_pressed(egui::PointerButton::Middle),
                i.pointer.middle_down(),
                i.pointer.delta(),
            )
        });
        // egui may run the UI twice in a frame; take each input once.
        if ui.ctx().current_pass_index() > 0 {
            return;
        }
        let view = &mut self.views[which];
        if over
            && zoom != 1.0
            && let Some(p) = pointer
        {
            let new = (view.zoom * zoom).clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
            // Keep the point under the pointer where it is.
            let centre = fit.center() + view.pan;
            let new_centre = p + (centre - p) * (new / view.zoom);
            view.pan = new_centre - fit.center();
            view.zoom = new;
        }
        if over {
            view.pan += scroll;
        }
        if middle_pressed && over {
            self.panning = true;
        }
        if !middle_down {
            self.panning = false;
        }
        // Motion from before the button went down doesn't count.
        if self.panning && !middle_pressed {
            view.pan += delta;
        }
    }

    /// Zoom level and a Fit button, while zoomed or panned.
    fn view_controls(&mut self, ui: &mut egui::Ui, clip: Rect, which: usize) {
        let view = self.views[which];
        if view == View::default() {
            return;
        }
        let area = Rect::from_min_size(
            clip.right_top() + egui::vec2(-120.0, 6.0),
            egui::vec2(114.0, 24.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Fit")
                    .on_hover_text("Show the whole preview")
                    .clicked()
                {
                    self.views[which] = View::default();
                }
                ui.label(format!("{:.0}%", view.zoom * 100.0));
            });
        });
    }

    /// Arrow keys move the active handle, or the whole selected surface (its
    /// input region in Input mode): 1 output pixel, 10 with Shift, 0.1 with
    /// Alt. Esc deselects the handle.
    fn keyboard_nudge(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        let Some(s) = self.selected.and_then(|id| project.surface(id)) else {
            self.active = None;
            return;
        };
        if self.show_mode {
            return;
        }
        let input = self.edit_mode == EditMode::Input;
        // A handle of another surface, or of another mode, no longer counts.
        let handle = self.active.filter(|&(id, h)| {
            id == s.id
                && match h {
                    Handle::Corner(_) => !input,
                    Handle::MeshPoint(_) => self.edit_mode == EditMode::Mesh,
                    Handle::MaskPoint { .. } => self.edit_mode == EditMode::Masks,
                    Handle::InputCorner(_) => input,
                }
        });
        self.active = handle;
        if ctx.egui_wants_keyboard_input() {
            return; // Typing in a text field.
        }
        // Each key press with its own modifiers: Shift may be released
        // within the same frame.
        let (mut dx, mut dy, mut escape) = (0.0_f32, 0.0_f32, false);
        ctx.input(|i| {
            for event in &i.events {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    continue;
                };
                let pixels = if modifiers.shift {
                    10.0
                } else if modifiers.alt {
                    0.1
                } else {
                    1.0
                };
                match key {
                    Key::ArrowRight => dx += pixels,
                    Key::ArrowLeft => dx -= pixels,
                    Key::ArrowDown => dy += pixels,
                    Key::ArrowUp => dy -= pixels,
                    Key::Escape => escape = true,
                    _ => {}
                }
            }
        });
        if escape {
            if self.active.is_none() {
                self.group.clear();
            }
            self.active = None;
        }
        let members = self.group_members(project);
        if members.len() > 1 && !input {
            if (dx, dy) != (0.0, 0.0) && !self.group_locked(project) {
                let [w, h] = info.output_size;
                let d = Vec2::new(dx / w, dy / h);
                let corners: group::Corners = members
                    .iter()
                    .map(|&(id, c)| (id, c.map(|p| p + d)))
                    .collect();
                if let Some(f) = &mut self.group_frame {
                    f.quad = f.quad.map(|p| p + d);
                    f.members = corners.clone();
                }
                actions.push(EditorAction::Continue(Command::SetGroupCorners { corners }));
            }
            return;
        }
        if (dx, dy) == (0.0, 0.0) || s.locked {
            return;
        }
        let [w, h] = if input {
            (info.source_size)(&s.source).unwrap_or([1920.0, 1080.0])
        } else {
            info.output_size
        };
        let delta = Vec2::new(dx / w, dy / h);
        if let Some(cmd) = nudge::nudge(s, handle.map(|(_, h)| h), input, delta) {
            actions.push(EditorAction::Continue(cmd));
        }
    }

    fn side_panel(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        if let Some(notice) = info.notice {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
        let show = self.show_mode;
        // No undo in show mode: it could change the mapping.
        if !show {
            self.undo_bar(ui, info, actions);
        }

        ui.horizontal(|ui| {
            ui.label("Surfaces (top first)");
            if !show
                && project.surfaces.len() > 1
                && ui
                    .small_button("All")
                    .on_hover_text("Select every surface, to move them together")
                    .clicked()
            {
                self.group = project
                    .surfaces
                    .iter()
                    .map(|s| s.id)
                    .filter(|&id| Some(id) != self.selected)
                    .collect();
            }
        });
        let count = project.surfaces.len();
        for (index, s) in project.surfaces.iter().enumerate().rev() {
            ui.horizontal(|ui| {
                let id = s.id;
                let mut visible = s.visible;
                if ui
                    .checkbox(&mut visible, "")
                    .on_hover_text("Show")
                    .changed()
                {
                    actions.push(EditorAction::Apply(Command::SetVisible { id, visible }));
                }
                let in_group = self.group.contains(&id);
                let status = s
                    .source
                    .can_be_lost()
                    .then(|| (info.source_status)(&s.source));
                status_dot(ui, status.as_ref());
                let r = ui
                    .selectable_label(self.selected == Some(id) || in_group, &s.name)
                    .on_hover_text("Ctrl-click (⌘-click) to select several");
                if r.clicked() {
                    let adding = ui.input(|i| i.modifiers.command || i.modifiers.shift);
                    if !adding || show {
                        self.selected = Some(id);
                        self.group.clear();
                    } else if self.selected == Some(id) {
                        // Hand "selected" to another member, if any.
                        if let Some(&next) = self.group.iter().next() {
                            self.group.remove(&next);
                            self.selected = Some(next);
                        }
                    } else if in_group {
                        self.group.remove(&id);
                    } else if self.selected.is_none() {
                        self.selected = Some(id);
                    } else {
                        self.group.insert(id);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if show {
                        let solo = ui
                            .selectable_label(s.solo, "S")
                            .on_hover_text("Solo: show only soloed surfaces");
                        if solo.clicked() {
                            let solo = !s.solo;
                            actions.push(EditorAction::Apply(Command::SetSolo { id, solo }));
                        }
                        return;
                    }
                    let down = ui
                        .add_enabled(
                            index > 0,
                            egui::Button::new(egui::RichText::new("▼").monospace()).small(),
                        )
                        .on_hover_text("Move down");
                    if down.clicked() {
                        let index = index - 1;
                        actions.push(EditorAction::Apply(Command::MoveSurface { id, index }));
                    }
                    let up = ui
                        .add_enabled(
                            index + 1 < count,
                            egui::Button::new(egui::RichText::new("▲").monospace()).small(),
                        )
                        .on_hover_text("Move up");
                    if up.clicked() {
                        let index = index + 1;
                        actions.push(EditorAction::Apply(Command::MoveSurface { id, index }));
                    }
                    let lock = ui
                        .selectable_label(s.locked, "L")
                        .on_hover_text("Lock the mapping against edits");
                    if lock.clicked() {
                        let locked = !s.locked;
                        actions.push(EditorAction::Apply(Command::SetLocked { id, locked }));
                    }
                    let solo = ui
                        .selectable_label(s.solo, "S")
                        .on_hover_text("Solo: show only soloed surfaces");
                    if solo.clicked() {
                        let solo = !s.solo;
                        actions.push(EditorAction::Apply(Command::SetSolo { id, solo }));
                    }
                });
            });
        }
        if !show {
            self.add_surface_menu(ui, project, actions);
        }
        ui.separator();
        self.scenes_panel(ui, project, info, actions);
        ui.separator();

        let members = self.group_members(project);
        if members.len() > 1 {
            ui.horizontal(|ui| {
                ui.strong(format!("{} surfaces selected", members.len()));
                if ui.small_button("Clear").clicked() {
                    self.group.clear();
                }
            });
            if self.group_locked(project) {
                ui.label("Some are locked, so they can't be moved.");
            } else if !show {
                ui.weak("Drag inside the frame to move them, a corner to scale or keystone, Shift-drag a corner to rotate. Arrow keys nudge.");
            }
            ui.separator();
        }
        if let Some(s) = self.selected.and_then(|id| project.surface(id)) {
            self.surface_controls(ui, s, info, actions);
        }
        ui.separator();
        self.output_controls(ui, info, actions);
        ui.separator();
        self.remote_controls(ui, project, info, actions);
        ui.separator();
        ui.small(info.status);
    }

    /// OSC, and MIDI bindings with learning.
    fn remote_controls(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        let control = &project.control;
        egui::CollapsingHeader::new("Remote control")
            .id_salt("remote")
            .show(ui, |ui| {
                let mut c = control.clone();
                ui.horizontal(|ui| {
                    let mut on = c.osc_port.is_some();
                    if ui
                        .checkbox(&mut on, "OSC on UDP port")
                        .on_hover_text(
                            "Listen for OSC from show control apps on every network interface",
                        )
                        .changed()
                    {
                        c.osc_port = on.then_some(DEFAULT_OSC_PORT);
                        actions.push(EditorAction::Apply(Command::SetControl {
                            control: c.clone(),
                        }));
                    }
                    if let Some(mut port) = c.osc_port
                        && ui
                            .add(egui::DragValue::new(&mut port).range(1024..=65535))
                            .changed()
                    {
                        c.osc_port = Some(port);
                        actions.push(EditorAction::Continue(Command::SetControl {
                            control: c.clone(),
                        }));
                    }
                });
                if let Some(status) = info.osc_status {
                    ui.weak(status);
                }
                ui.add_space(4.0);
                self.phone_remote(ui, control, info, actions);
                ui.add_space(4.0);
                if info.midi_ports.is_empty() {
                    ui.weak("No MIDI inputs found");
                } else {
                    ui.weak(format!("MIDI: {}", info.midi_ports.join(", ")));
                }
                let mut remove = None;
                for (i, b) in control.midi.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(b.input.to_string());
                        ui.label(b.action.label(project));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                    });
                }
                if let Some(i) = remove {
                    let mut c = control.clone();
                    c.midi.remove(i);
                    actions.push(EditorAction::Apply(Command::SetControl { control: c }));
                }
                match info.learning {
                    Some(action) => {
                        ui.horizontal(|ui| {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("Move a MIDI control for {}…", action.label(project)),
                            );
                            if ui.button("Cancel").clicked() {
                                actions.push(EditorAction::LearnMidi(None));
                            }
                        });
                    }
                    None => self.learn_row(ui, project, actions),
                }
            });
    }

    /// Choose an action, then "Learn" binds the next MIDI control moved.
    fn learn_row(&mut self, ui: &mut egui::Ui, project: &Project, actions: &mut Vec<EditorAction>) {
        let mut choices = vec![
            ControlAction::NextScene,
            ControlAction::PreviousScene,
            ControlAction::Blackout,
            ControlAction::Master,
            ControlAction::RestartVideos,
        ];
        choices.extend(
            project
                .scenes
                .iter()
                .map(|s| ControlAction::RecallScene(s.id)),
        );
        choices.extend(
            project
                .surfaces
                .iter()
                .map(|s| ControlAction::Opacity(s.id)),
        );
        let choice = match &self.learn_choice {
            Some(c) if choices.contains(c) => c.clone(),
            _ => ControlAction::NextScene,
        };
        ui.horizontal(|ui| {
            let mut chosen = choice.clone();
            egui::ComboBox::from_id_salt("learn-action")
                .selected_text(chosen.label(project))
                .width(130.0)
                .show_ui(ui, |ui| {
                    for c in &choices {
                        ui.selectable_value(&mut chosen, c.clone(), c.label(project));
                    }
                });
            if ui
                .button("Learn")
                .on_hover_text("Bind the next MIDI key, pad, knob or fader you move")
                .clicked()
            {
                actions.push(EditorAction::LearnMidi(Some(chosen.clone())));
            }
            self.learn_choice = Some(chosen);
        });
    }

    /// The scene list: click to change scene. Below it, the active scene's
    /// name and buttons, and fade and cycle settings.
    fn scenes_panel(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        egui::CollapsingHeader::new(format!("Scenes ({})", project.scenes.len()))
            .id_salt("scenes")
            .default_open(true)
            .show(ui, |ui| {
                let count = project.scenes.len();
                for (index, scene) in project.scenes.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let active = info.active_scene == Some(scene.id);
                        // The active scene, changed since it was recalled.
                        let modified = active && !project.has_looks(&scene.looks);
                        let label = format!(
                            "{} {}{}",
                            index + 1,
                            scene.name,
                            if modified { " *" } else { "" }
                        );
                        let r = ui.selectable_label(active, label);
                        let r = if modified {
                            r.on_hover_text("Looks changed since this scene was recalled")
                        } else {
                            r.on_hover_text("Change to this scene")
                        };
                        if r.clicked() {
                            actions.push(EditorAction::RecallScene(scene.id));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut in_cycle = scene.in_cycle;
                            if ui
                                .checkbox(&mut in_cycle, "")
                                .on_hover_text("Part of the automatic cycle")
                                .changed()
                            {
                                let mut scene = scene.clone();
                                scene.in_cycle = in_cycle;
                                actions.push(EditorAction::Apply(Command::SetScene { scene }));
                            }
                        });
                    });
                }
                if ui
                    .button("Save looks as new scene")
                    .on_hover_text("Every surface's source, visibility, opacity and colour")
                    .clicked()
                {
                    actions.push(EditorAction::Apply(Command::CaptureScene {
                        name: format!("Scene {}", count + 1),
                        index: count,
                    }));
                }
                if let Some((index, scene)) = info
                    .active_scene
                    .and_then(|id| project.scenes.iter().enumerate().find(|(_, s)| s.id == id))
                {
                    ui.horizontal(|ui| {
                        let mut name = scene.name.clone();
                        let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(120.0));
                        if r.changed() {
                            let mut scene = scene.clone();
                            scene.name = name;
                            actions.push(EditorAction::Continue(Command::SetScene { scene }));
                        }
                    });
                    ui.horizontal(|ui| {
                        let update = ui
                            .button("Update")
                            .on_hover_text("Replace this scene with the current looks");
                        if update.clicked() {
                            let mut scene = scene.clone();
                            scene.looks = blotter_core::capture_looks(project);
                            actions.push(EditorAction::Apply(Command::SetScene { scene }));
                        }
                        let id = scene.id;
                        if ui.button("Delete").clicked() {
                            actions.push(EditorAction::Apply(Command::RemoveScene { id }));
                        }
                        let up = ui.add_enabled(
                            index > 0,
                            egui::Button::new(egui::RichText::new("▲").monospace()).small(),
                        );
                        if up.on_hover_text("Earlier in the list").clicked() {
                            let index = index - 1;
                            actions.push(EditorAction::Apply(Command::MoveScene { id, index }));
                        }
                        let down = ui.add_enabled(
                            index + 1 < count,
                            egui::Button::new(egui::RichText::new("▼").monospace()).small(),
                        );
                        if down.on_hover_text("Later in the list").clicked() {
                            let index = index + 1;
                            actions.push(EditorAction::Apply(Command::MoveScene { id, index }));
                        }
                    });
                }
                scene_settings(ui, &project.scene_settings, info, actions);
            });
    }

    fn add_surface_menu(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        actions: &mut Vec<EditorAction>,
    ) {
        ui.menu_button("Add surface", |ui| {
            let n = project.surfaces.len() + 1;
            let shapes: [(&str, NewMasks); 3] = [
                ("Quad", Vec::new),
                ("Triangle", || {
                    vec![Mask::triangle("Outline", MaskMode::ShowOnly)]
                }),
                ("Circle", || {
                    let (min, max) = (Vec2::new(0.0, 0.0), Vec2::new(1.0, 1.0));
                    vec![Mask::ellipse("Outline", MaskMode::ShowOnly, min, max)]
                }),
            ];
            for (label, masks) in shapes {
                if ui.button(label).clicked() {
                    let name = format!("{label} {n}");
                    actions.push(EditorAction::Apply(Command::NewSurface {
                        name,
                        masks: masks(),
                    }));
                }
            }
        });
    }

    /// Controls for the selected surface. In show mode, only its look.
    fn surface_controls(
        &mut self,
        ui: &mut egui::Ui,
        s: &Surface,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        {
            let id = s.id;
            if self.show_mode {
                ui.strong(&s.name);
            } else {
                let mut name = s.name.clone();
                if ui.text_edit_singleline(&mut name).changed() {
                    actions.push(EditorAction::Continue(Command::Rename { id, name }));
                }
            }
            let mut opacity = s.opacity;
            let r = ui.add(egui::Slider::new(&mut opacity, 0.0..=1.0).text("Opacity"));
            if r.changed() {
                actions.push(gesture(&r, Command::SetOpacity { id, opacity }));
            }
            let mut blend = s.blend;
            egui::ComboBox::from_label("Blend")
                .selected_text(blend.label())
                .show_ui(ui, |ui| {
                    for mode in BlendMode::ALL {
                        ui.selectable_value(&mut blend, mode, mode.label());
                    }
                });
            if blend != s.blend {
                actions.push(EditorAction::Apply(Command::SetBlend { id, blend }));
            }
            color_controls(ui, s, actions);
            source_picker(ui, id, &s.source, SourceSlot::Main, info, actions);
            when_lost_controls(ui, s, info, actions);
            if self.show_mode {
                return;
            }
            ui.horizontal(|ui| {
                ui.label("Edit");
                ui.selectable_value(&mut self.edit_mode, EditMode::Mesh, "Mesh");
                ui.selectable_value(&mut self.edit_mode, EditMode::Masks, "Masks");
                ui.selectable_value(&mut self.edit_mode, EditMode::Input, "Input");
            });
            if s.locked {
                ui.label("Locked (L in the list): the mapping can't be changed.");
            }
            ui.add_enabled_ui(!s.locked, |ui| {
                match self.edit_mode {
                    EditMode::Mesh => mesh_controls(ui, id, &s.mesh, actions),
                    EditMode::Masks => self.mask_controls(ui, s, actions),
                    EditMode::Input => input_controls(ui, s, actions),
                }
                if ui.button("Remove surface").clicked() {
                    actions.push(EditorAction::Apply(Command::RemoveSurface { id }));
                }
            });
        }
    }

    fn undo_bar(&self, ui: &mut egui::Ui, info: &EditorInfo, actions: &mut Vec<EditorAction>) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(info.can_undo, egui::Button::new("Undo"))
                .clicked()
            {
                actions.push(EditorAction::Undo);
            }
            if ui
                .add_enabled(info.can_redo, egui::Button::new("Redo"))
                .clicked()
            {
                actions.push(EditorAction::Redo);
            }
        });
        ui.separator();
    }

    /// Enters show mode, or shows that it is on with a way out.
    fn show_mode_bar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<EditorAction>) {
        if self.show_mode {
            let banner = egui::Frame::new()
                .fill(Color32::from_rgb(120, 20, 20))
                .inner_margin(6.0)
                .corner_radius(4.0);
            banner.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("SHOW MODE")
                            .strong()
                            .color(Color32::WHITE),
                    );
                    if ui.button("Exit…").clicked() {
                        self.confirm_exit_show = true;
                    }
                });
                ui.label(
                    egui::RichText::new("Mapping locked. Looks and scenes stay live.")
                        .small()
                        .color(Color32::from_gray(230)),
                );
            });
        } else if ui
            .button("Enter show mode")
            .on_hover_text(
                "Lock the whole mapping and hide editing aids on the projector. Looks and scenes stay live.",
            )
            .clicked()
        {
            actions.push(EditorAction::SetShowMode(true));
        }
    }

    fn confirm_exit_show_dialog(&mut self, ui: &egui::Ui, actions: &mut Vec<EditorAction>) {
        if !self.confirm_exit_show {
            return;
        }
        if !self.show_mode {
            self.confirm_exit_show = false;
            return;
        }
        let id = ui.make_persistent_id("confirm-exit-show");
        let response = egui::Modal::new(id).show(ui.ctx(), |ui| {
            ui.heading("Leave show mode?");
            ui.label(EXIT_SHOW_TEXT);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Leave show mode").clicked() {
                    actions.push(EditorAction::SetShowMode(false));
                    self.confirm_exit_show = false;
                }
                if ui.button("Stay").clicked() {
                    self.confirm_exit_show = false;
                }
            });
        });
        if response.should_close() {
            self.confirm_exit_show = false;
        }
    }

    fn confirm_dialog(&mut self, ui: &egui::Ui, actions: &mut Vec<EditorAction>) {
        let Some(pending) = self.confirm else { return };
        let id = ui.make_persistent_id("confirm-discard");
        let response = egui::Modal::new(id).show(ui.ctx(), |ui| {
            ui.heading("Discard unsaved changes?");
            ui.label("The current project has changes that are not saved to its file.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Discard changes").clicked() {
                    actions.push(match pending {
                        Pending::New => EditorAction::New,
                        Pending::Open => EditorAction::Open,
                    });
                    self.confirm = None;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        });
        if response.should_close() {
            self.confirm = None;
        }
    }

    fn output_controls(
        &mut self,
        ui: &mut egui::Ui,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        ui.label("Output");
        if !self.show_mode {
            ui.checkbox(&mut self.projector_outlines, "Outlines on projector")
                .on_hover_text("Show every surface's outline on the output, the selected one highlighted, for lining up. Not saved.");
        }
        if let Some(mut on) = info.autostart
            && ui
                .checkbox(&mut on, "Start at login")
                .on_hover_text(
                    "Start Blotter when you log in, resuming the last show on the same \
                     projector, and start it again if it ever crashes",
                )
                .changed()
        {
            actions.push(EditorAction::SetAutostart(on));
        }
        if let Some(note) = info.output_note {
            ui.label(note);
            return;
        }
        if info.monitors.is_empty() {
            ui.weak("No monitors found");
            return;
        }
        self.monitor_choice = self.monitor_choice.min(info.monitors.len() - 1);
        egui::ComboBox::from_id_salt("output-monitor")
            .selected_text(&info.monitors[self.monitor_choice])
            .show_ui(ui, |ui| {
                for (i, name) in info.monitors.iter().enumerate() {
                    ui.selectable_value(&mut self.monitor_choice, i, name);
                }
            });
        match info.output_monitor {
            Some(open) => {
                if open != self.monitor_choice && ui.button("Move output here").clicked() {
                    actions.push(EditorAction::OpenOutput(self.monitor_choice));
                }
                if ui.button("Close output").clicked() {
                    actions.push(EditorAction::CloseOutput);
                }
            }
            None => {
                if ui.button("Open fullscreen output").clicked() {
                    actions.push(EditorAction::OpenOutput(self.monitor_choice));
                }
            }
        }
    }

    /// Turning the phone remote on and off, and its link as text and QR
    /// code.
    fn phone_remote(
        &mut self,
        ui: &mut egui::Ui,
        control: &blotter_core::ControlSettings,
        info: &EditorInfo,
        actions: &mut Vec<EditorAction>,
    ) {
        let mut c = control.clone();
        ui.horizontal(|ui| {
            let mut on = c.remote_port.is_some();
            if ui
                .checkbox(&mut on, "Phone remote on port")
                .on_hover_text(
                    "Control scenes, blackout and levels from any phone or tablet on \
                     the same network, in its web browser",
                )
                .changed()
            {
                c.remote_port = on.then_some(DEFAULT_REMOTE_PORT);
                if on && c.remote_key.is_empty() {
                    c.remote_key = blotter_core::ControlSettings::new_remote_key();
                }
                actions.push(EditorAction::Apply(Command::SetControl {
                    control: c.clone(),
                }));
            }
            if let Some(mut port) = c.remote_port
                && ui
                    .add(egui::DragValue::new(&mut port).range(1024..=65535))
                    .changed()
            {
                c.remote_port = Some(port);
                actions.push(EditorAction::Continue(Command::SetControl {
                    control: c.clone(),
                }));
            }
        });
        if c.remote_port.is_none() {
            return;
        }
        if let Some(status) = info.remote_status {
            ui.colored_label(ui.visuals().warn_fg_color, status);
        }
        let urls = info.remote_urls;
        if urls.is_empty() {
            return;
        }
        self.remote_url_choice = self.remote_url_choice.min(urls.len() - 1);
        let url = &urls[self.remote_url_choice];
        ui.weak("Scan with the phone's camera, or open:");
        ui.horizontal(|ui| {
            if urls.len() > 1 {
                egui::ComboBox::from_id_salt("remote-url")
                    .selected_text(url.as_str())
                    .width(170.0)
                    .show_ui(ui, |ui| {
                        for (i, u) in urls.iter().enumerate() {
                            ui.selectable_value(&mut self.remote_url_choice, i, u);
                        }
                    })
                    .response
                    .on_hover_text("One link per network this computer is on");
            } else {
                ui.label(egui::RichText::new(url).small());
            }
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(url.clone());
            }
        });
        if self.qr.as_ref().is_none_or(|(u, ..)| u != url) {
            self.qr = qrcode::QrCode::new(url.as_bytes()).ok().map(|code| {
                let modules = code
                    .to_colors()
                    .into_iter()
                    .map(|c| c == qrcode::Color::Dark)
                    .collect();
                (url.clone(), modules, code.width())
            });
        }
        if let Some((_, modules, width)) = &self.qr {
            draw_qr(ui, modules, *width);
        }
        if ui
            .small_button("New access code")
            .on_hover_text("Phones with the old link stop working")
            .clicked()
        {
            c.remote_key = blotter_core::ControlSettings::new_remote_key();
            actions.push(EditorAction::Apply(Command::SetControl { control: c }));
        }
    }

    /// The selected surfaces with their corners, if more than one is
    /// selected (in drawing order).
    fn group_members(&self, project: &Project) -> group::Corners {
        if self.group.is_empty() {
            return Vec::new();
        }
        project
            .surfaces
            .iter()
            .filter(|s| Some(s.id) == self.selected || self.group.contains(&s.id))
            .map(|s| (s.id, s.corners))
            .collect()
    }

    fn group_locked(&self, project: &Project) -> bool {
        self.group_members(project)
            .iter()
            .any(|(id, _)| project.surface(*id).is_some_and(|s| s.locked))
    }

    /// A frame around the selected surfaces, to transform them together.
    fn group_handles(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        project: &Project,
        members: group::Corners,
        actions: &mut Vec<EditorAction>,
    ) {
        let to_screen = |p: Vec2| rect.min + egui::vec2(p.x * rect.width(), p.y * rect.height());
        let from_screen = |p: Pos2| {
            let n = (p - rect.min) / rect.size();
            Vec2::new(n.x, n.y)
        };
        let painter = ui.painter_at(rect);
        let yellow = Color32::from_rgb(255, 200, 0);
        for s in project.drawn_surfaces() {
            let member = members.iter().any(|(id, _)| *id == s.id);
            let colour = if member {
                yellow.gamma_multiply(0.7)
            } else {
                Color32::from_gray(120)
            };
            let h = s.homography();
            let outline: Vec<Pos2> = s
                .mesh
                .outline(CURVE_SAMPLES)
                .into_iter()
                .filter_map(|p| h.and_then(|h| h.apply(p)).map(to_screen))
                .collect();
            painter.add(egui::Shape::closed_line(outline, Stroke::new(1.0, colour)));
        }

        let Some(bbox) = group::bounding_quad(&members) else {
            return;
        };
        let quad = match &self.group_frame {
            Some(f) if f.members == members => f.quad,
            _ => bbox,
        };
        self.group_frame = Some(group::Frame {
            members: members.clone(),
            quad,
        });
        let screen = quad.map(to_screen);
        let locked = self.group_locked(project);
        let frame_colour = if locked {
            Color32::from_gray(140)
        } else {
            yellow
        };
        haloed_outline(&painter, &screen, 2.0, frame_colour);
        if locked {
            return;
        }

        // Moves the group to a new frame, from where the drag started.
        let mut move_to = |editor: &mut Self, r: &egui::Response, new: [Vec2; 4]| {
            let Some(drag) = &editor.group_drag else {
                return;
            };
            if let Some(corners) = group::transform(&drag.start.members, drag.start.quad, new) {
                editor.group_frame = Some(group::Frame {
                    members: corners.clone(),
                    quad: new,
                });
                actions.push(gesture(r, Command::SetGroupCorners { corners }));
            }
        };

        // Dragging inside the frame moves the group. Added first, so the
        // corner handles win over it.
        let body = ui.interact(rect, ui.make_persistent_id("group-body"), Sense::drag());
        if body.drag_started_by(egui::PointerButton::Primary)
            && let Some(pos) = body.interact_pointer_pos()
            && inside_quad(screen, pos)
        {
            self.group_drag = Some(group::Drag {
                start: group::Frame {
                    members: members.clone(),
                    quad,
                },
                grab: from_screen(pos),
            });
        }
        if body.dragged_by(egui::PointerButton::Primary)
            && let Some(pos) = body.interact_pointer_pos()
            && let Some(drag) = &self.group_drag
        {
            let d = from_screen(pos) - drag.grab;
            let new = drag.start.quad.map(|p| p + d);
            move_to(self, &body, new);
        }

        for (corner, &centre) in screen.iter().enumerate() {
            let hit = Rect::from_center_size(centre, egui::Vec2::splat(HANDLE_RADIUS * 3.0));
            let r = ui.interact(
                hit,
                ui.make_persistent_id(("group-corner", corner)),
                Sense::drag(),
            );
            if r.drag_started_by(egui::PointerButton::Primary) {
                self.group_drag = Some(group::Drag {
                    start: group::Frame {
                        members: members.clone(),
                        quad,
                    },
                    grab: quad[corner],
                });
            }
            if r.dragged_by(egui::PointerButton::Primary)
                && let Some(pos) = r.interact_pointer_pos()
                && let Some(drag) = &self.group_drag
            {
                let pos = from_screen(pos);
                let new = if ui.input(|i| i.modifiers.shift) {
                    group::rotate_scale(drag.start.quad, drag.start.quad[corner], pos)
                } else {
                    let mut q = drag.start.quad;
                    q[corner] = pos;
                    q
                };
                move_to(self, &r, new);
            }
            let fill = if r.hovered() || r.dragged() {
                yellow
            } else {
                Color32::TRANSPARENT
            };
            painter.circle(centre, HANDLE_RADIUS, fill, Stroke::new(2.0, yellow));
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.group_drag = None;
        }
    }

    /// Outlines and draggable corner handles drawn over the preview.
    fn handles(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        project: &Project,
        actions: &mut Vec<EditorAction>,
    ) {
        let members = self.group_members(project);
        if members.len() > 1 {
            return self.group_handles(ui, rect, project, members, actions);
        }
        let to_screen = |p: Vec2| rect.min + egui::vec2(p.x * rect.width(), p.y * rect.height());
        let from_screen = |p: Pos2| {
            let n = (p - rect.min) / rect.size();
            Vec2::new(n.x, n.y)
        };
        let painter = ui.painter_at(rect);

        // Selected surface last, so its handles win when they overlap others.
        let mut order: Vec<_> = project.drawn_surfaces().collect();
        order.sort_by_key(|s| Some(s.id) == self.selected);

        for s in order {
            let selected = Some(s.id) == self.selected;
            let colour = if selected {
                Color32::from_rgb(255, 200, 0)
            } else {
                Color32::from_gray(160)
            };
            let homography = s.homography();
            let local_to_screen = |p: Vec2| homography.and_then(|h| h.apply(p)).map(to_screen);

            // Outline along the (possibly curved) mesh boundary.
            let outline: Vec<Pos2> = s
                .mesh
                .outline(CURVE_SAMPLES)
                .into_iter()
                .filter_map(local_to_screen)
                .collect();
            if outline.len() > 2 {
                painter.add(egui::Shape::closed_line(outline, Stroke::new(1.0, colour)));
            } else {
                let pts = s.corners.map(to_screen).to_vec();
                painter.add(egui::Shape::closed_line(pts, Stroke::new(1.0, colour)));
            }

            if s.locked {
                continue; // Outline only: no handles to bump.
            }

            if selected
                && self.edit_mode == EditMode::Masks
                && let Some(h) = homography
                && let Some(inverse) = h.inverse()
            {
                self.mask_handles(ui, rect, s, h, inverse, actions);
            }

            if selected
                && self.edit_mode == EditMode::Mesh
                && let Some(h) = homography
                && let Some(inverse) = h.inverse()
            {
                let grid = Stroke::new(1.0, colour.gamma_multiply(0.45));
                for line in mesh_grid_lines(&s.mesh) {
                    let pts: Vec<Pos2> = line.into_iter().filter_map(local_to_screen).collect();
                    painter.add(egui::Shape::line(pts, grid));
                }
                for (index, &local) in s.mesh.points().iter().enumerate() {
                    if s.mesh.is_corner(index) {
                        continue;
                    }
                    let Some(centre) = local_to_screen(local) else {
                        continue;
                    };
                    let hit = Rect::from_center_size(centre, egui::Vec2::splat(POINT_RADIUS * 3.0));
                    let id = ui.make_persistent_id(("mesh-point", s.id, index));
                    let r = ui.interact(hit, id, Sense::click_and_drag());
                    let handle = (s.id, Handle::MeshPoint(index));
                    if r.drag_started() || r.clicked() {
                        self.active = Some(handle);
                    }
                    if r.dragged_by(egui::PointerButton::Primary)
                        && let Some(pos) = r.interact_pointer_pos()
                        && let Some(local) = inverse.apply(from_screen(pos))
                        && h.in_front(local)
                    {
                        let cmd = Command::SetMeshPoint {
                            id: s.id,
                            index,
                            pos: local,
                        };
                        actions.push(gesture(&r, cmd));
                    }
                    let fill = if r.hovered() || r.dragged() {
                        colour
                    } else {
                        Color32::TRANSPARENT
                    };
                    painter.circle(centre, POINT_RADIUS, fill, Stroke::new(1.5, colour));
                    if self.active == Some(handle) {
                        active_dot(&painter, centre);
                    }
                }
            }

            // Corners snap to other surfaces' corners and the output's
            // corners, edges and centre lines.
            let mut snap_points: Vec<Pos2> = project
                .drawn_surfaces()
                .filter(|o| o.id != s.id)
                .flat_map(|o| o.corners.map(to_screen))
                .collect();
            snap_points.extend(frame_points(rect));
            let (xs, ys) = frame_lines(rect);

            // Corners last, so they win over mesh points next to them.
            for (corner, &corner_pos) in s.corners.iter().enumerate() {
                let centre = to_screen(corner_pos);
                let hit = Rect::from_center_size(centre, egui::Vec2::splat(HANDLE_RADIUS * 3.0));
                let r = ui.interact(
                    hit,
                    ui.make_persistent_id(("corner", s.id, corner)),
                    Sense::click_and_drag(),
                );
                let handle = (s.id, Handle::Corner(corner));
                if r.drag_started() || r.clicked() {
                    self.selected = Some(s.id);
                    self.active = Some(handle);
                }
                if r.dragged_by(egui::PointerButton::Primary)
                    && let Some(pos) = r.interact_pointer_pos()
                {
                    let pos = snapped(ui, &painter, pos, &snap_points, &xs, &ys);
                    let cmd = Command::SetCorner {
                        id: s.id,
                        corner,
                        pos: s.constrain_corner(corner, from_screen(pos)),
                    };
                    actions.push(gesture(&r, cmd));
                }
                let fill = if r.hovered() || r.dragged() {
                    colour
                } else {
                    Color32::TRANSPARENT
                };
                painter.circle(centre, HANDLE_RADIUS, fill, Stroke::new(2.0, colour));
                if self.active == Some(handle) {
                    active_dot(&painter, centre);
                }
            }
        }
    }
}

/// Marks the handle the arrow keys move.
fn active_dot(painter: &egui::Painter, centre: Pos2) {
    painter.circle_filled(centre, 2.5, Color32::WHITE);
}

/// Snap targets of a frame (the output or a source): corners, edge
/// midpoints and centre.
fn frame_points(rect: Rect) -> Vec<Pos2> {
    let (l, c, r) = (rect.left(), rect.center().x, rect.right());
    let (t, m, b) = (rect.top(), rect.center().y, rect.bottom());
    vec![
        Pos2::new(l, t),
        Pos2::new(r, t),
        Pos2::new(r, b),
        Pos2::new(l, b),
        Pos2::new(c, t),
        Pos2::new(c, b),
        Pos2::new(l, m),
        Pos2::new(r, m),
        Pos2::new(c, m),
    ]
}

/// A frame's edges and centre lines: x positions, then y positions.
fn frame_lines(rect: Rect) -> ([f32; 3], [f32; 3]) {
    (
        [rect.left(), rect.center().x, rect.right()],
        [rect.top(), rect.center().y, rect.bottom()],
    )
}

/// `pos` snapped to the targets unless Ctrl (⌘ on macOS) is held, with a
/// marker drawn where it snapped.
fn snapped(
    ui: &egui::Ui,
    painter: &egui::Painter,
    pos: Pos2,
    points: &[Pos2],
    xs: &[f32],
    ys: &[f32],
) -> Pos2 {
    if ui.input(|i| i.modifiers.command) {
        return pos;
    }
    let (pos, hit) = snap(pos, points, xs, ys);
    if hit {
        let cyan = Color32::from_rgb(80, 220, 255);
        painter.circle_stroke(pos, HANDLE_RADIUS + 4.0, Stroke::new(1.5, cyan));
    }
    pos
}

impl Editor {
    /// The whole source, with the input regions of the surfaces that show it.
    fn input_handles(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        project: &Project,
        source: &Source,
        actions: &mut Vec<EditorAction>,
    ) {
        let to_screen = |p: Vec2| rect.min + egui::vec2(p.x * rect.width(), p.y * rect.height());
        let from_screen = |p: Pos2| {
            let n = (p - rect.min) / rect.size();
            Vec2::new(n.x, n.y)
        };
        let painter = ui.painter_at(rect);
        let Some(selected) = self.selected.and_then(|id| project.surface(id)) else {
            return;
        };

        // Clicks and drags on the source itself: drag inside the selected
        // region to move it; click another surface's region to select it.
        let background = ui.interact(
            rect,
            ui.make_persistent_id("input-background"),
            Sense::click_and_drag(),
        );
        let others = project
            .surfaces
            .iter()
            .filter(|s| s.id != selected.id && s.source == *source);
        for s in others.clone() {
            let quad = s.input.map(to_screen);
            let colour = Color32::from_rgb(140, 200, 255);
            haloed_outline(&painter, &quad, 1.5, colour);
            painter.text(
                quad[0] + egui::vec2(4.0, 2.0),
                egui::Align2::LEFT_TOP,
                &s.name,
                egui::FontId::proportional(12.0),
                colour,
            );
        }
        if background.clicked()
            && let Some(pos) = background.interact_pointer_pos()
            && !inside_quad(selected.input.map(to_screen), pos)
            && let Some(s) = others
                .clone()
                .find(|s| inside_quad(s.input.map(to_screen), pos))
        {
            self.selected = Some(s.id);
        }
        if background.drag_started_by(egui::PointerButton::Primary) {
            self.moving_input = ui
                .input(|i| i.pointer.press_origin())
                .filter(|&start| inside_quad(selected.input.map(to_screen), start))
                .map(|start| (selected.input, start));
        }
        if !background.dragged_by(egui::PointerButton::Primary) || selected.locked {
            self.moving_input = None;
        }
        if let Some((start_input, start)) = self.moving_input
            && let Some(pos) = background.interact_pointer_pos()
        {
            // From the drag's start, so the region stays under the pointer
            // even after it has been held back at the source's edge.
            let d = (pos - start) / rect.size();
            let input = shift_inside_unit(start_input, Vec2::new(d.x, d.y));
            if input != selected.input {
                let cmd = Command::SetInput {
                    id: selected.id,
                    input,
                };
                actions.push(gesture(&background, cmd));
            }
        }

        let colour = Color32::from_rgb(255, 200, 0);
        let quad = selected.input.map(to_screen);
        haloed_outline(&painter, &quad, 2.0, colour);
        painter.text(
            quad[0] + egui::vec2(4.0, 2.0),
            egui::Align2::LEFT_TOP,
            &selected.name,
            egui::FontId::proportional(12.0),
            colour,
        );
        if selected.locked {
            return;
        }
        // Input corners snap to the other regions on this source, and to
        // the source's corners, edges and centre lines.
        let mut snap_points: Vec<Pos2> = others
            .clone()
            .flat_map(|o| o.input.map(to_screen))
            .collect();
        snap_points.extend(frame_points(rect));
        let (xs, ys) = frame_lines(rect);
        for (corner, centre) in quad.into_iter().enumerate() {
            let hit = Rect::from_center_size(centre, egui::Vec2::splat(HANDLE_RADIUS * 3.0));
            let r = ui.interact(
                hit,
                ui.make_persistent_id(("input-corner", selected.id, corner)),
                Sense::click_and_drag(),
            );
            let handle = (selected.id, Handle::InputCorner(corner));
            if r.drag_started() || r.clicked() {
                self.active = Some(handle);
            }
            if r.dragged_by(egui::PointerButton::Primary)
                && let Some(pos) = r.interact_pointer_pos()
            {
                let pos = snapped(ui, &painter, pos, &snap_points, &xs, &ys);
                let cmd = Command::SetInputCorner {
                    id: selected.id,
                    corner,
                    pos: selected.constrain_input_corner(corner, from_screen(pos)),
                };
                actions.push(gesture(&r, cmd));
            }
            let fill = if r.hovered() || r.dragged() {
                colour
            } else {
                Color32::TRANSPARENT
            };
            painter.circle(centre, HANDLE_RADIUS, fill, Stroke::new(2.0, colour));
            if self.active == Some(handle) {
                active_dot(&painter, centre);
            }
        }
    }

    fn mask_controls(&mut self, ui: &mut egui::Ui, s: &Surface, actions: &mut Vec<EditorAction>) {
        let id = s.id;
        for (index, mask) in s.masks.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(self.selected_mask == index, &mask.name)
                    .clicked()
                {
                    self.selected_mask = index;
                }
                let mut mode = mask.mode;
                egui::ComboBox::from_id_salt(("mask-mode", id, index))
                    .selected_text(mode_label(mode))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut mode, MaskMode::Hide, mode_label(MaskMode::Hide));
                        ui.selectable_value(
                            &mut mode,
                            MaskMode::ShowOnly,
                            mode_label(MaskMode::ShowOnly),
                        );
                    });
                if mode != mask.mode {
                    let mut m = mask.clone();
                    m.mode = mode;
                    actions.push(EditorAction::Apply(Command::SetMask { id, index, mask: m }));
                }
                if ui.small_button("×").on_hover_text("Delete mask").clicked() {
                    actions.push(EditorAction::Apply(Command::RemoveMask { id, index }));
                }
            });
        }
        if let Some(mask) = s.masks.get(self.selected_mask) {
            let index = self.selected_mask;
            let mut feather = mask.feather() / MAX_FEATHER * 100.0;
            let r = ui.add(
                egui::Slider::new(&mut feather, 0.0..=100.0)
                    .text("Soft edge")
                    .suffix("%"),
            );
            if r.changed() {
                let mut m = mask.clone();
                m.set_feather(feather / 100.0 * MAX_FEATHER);
                actions.push(gesture(&r, Command::SetMask { id, index, mask: m }));
            }
        }
        ui.menu_button("Add mask", |ui| {
            let (min, max) = (Vec2::new(0.35, 0.35), Vec2::new(0.65, 0.65));
            let n = s.masks.len() + 1;
            let new = if ui.button("Rectangle").clicked() {
                Some(Mask::rectangle(
                    format!("Mask {n}"),
                    MaskMode::Hide,
                    min,
                    max,
                ))
            } else if ui.button("Circle").clicked() {
                Some(Mask::ellipse(format!("Mask {n}"), MaskMode::Hide, min, max))
            } else {
                None
            };
            if let Some(mask) = new {
                let index = s.masks.len();
                actions.push(EditorAction::Apply(Command::AddMask { id, index, mask }));
                self.selected_mask = index;
            }
        });
        ui.weak(
            "Drag points. Double-click an edge to add a point; right-click a point to remove it.",
        );
    }

    /// Mask outlines and point handles for the selected surface.
    fn mask_handles(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        s: &Surface,
        homography: Homography,
        inverse: Homography,
        actions: &mut Vec<EditorAction>,
    ) {
        let painter = ui.painter_at(rect);
        let uv_to_screen = |uv: Vec2| {
            let local = s.mesh.eval(uv.x, uv.y);
            homography
                .apply(local)
                .map(|p| rect.min + egui::vec2(p.x * rect.width(), p.y * rect.height()))
        };
        let screen_to_uv = |p: Pos2| {
            let n = (p - rect.min) / rect.size();
            let local = inverse.apply(Vec2::new(n.x, n.y))?;
            s.mesh.invert(local)
        };
        let id = s.id;
        let mut point_hovered = false;

        for (m, mask) in s.masks.iter().enumerate() {
            let active = m == self.selected_mask;
            let base = match mask.mode {
                MaskMode::Hide => Color32::from_rgb(255, 90, 90),
                MaskMode::ShowOnly => Color32::from_rgb(80, 200, 255),
            };
            let colour = if active {
                base
            } else {
                base.gamma_multiply(0.5)
            };

            // Edges are straight in texture space and follow the mesh on screen.
            let pts = mask.points();
            let mut outline = Vec::new();
            for (i, &a) in pts.iter().enumerate() {
                let b = pts[(i + 1) % pts.len()];
                for k in 0..MASK_EDGE_SAMPLES {
                    let t = k as f32 / MASK_EDGE_SAMPLES as f32;
                    outline.extend(uv_to_screen(a.lerp(b, t)));
                }
            }
            painter.add(egui::Shape::closed_line(
                outline,
                Stroke::new(if active { 2.0 } else { 1.0 }, colour),
            ));

            for (index, &uv) in pts.iter().enumerate() {
                let Some(centre) = uv_to_screen(uv) else {
                    continue;
                };
                let hit = Rect::from_center_size(centre, egui::Vec2::splat(POINT_RADIUS * 3.0));
                let r = ui.interact(
                    hit,
                    ui.make_persistent_id(("mask-point", id, m, index)),
                    Sense::click_and_drag(),
                );
                point_hovered |= r.hovered();
                let handle = (
                    id,
                    Handle::MaskPoint {
                        mask: m,
                        point: index,
                    },
                );
                if r.drag_started() || r.clicked() {
                    self.selected_mask = m;
                    self.active = Some(handle);
                }
                if r.dragged_by(egui::PointerButton::Primary)
                    && let Some(pos) = r.interact_pointer_pos()
                    && let Some(uv) = screen_to_uv(pos)
                {
                    let cmd = Command::SetMaskPoint {
                        id,
                        mask: m,
                        point: index,
                        pos: uv,
                    };
                    actions.push(gesture(&r, cmd));
                }
                if r.secondary_clicked() {
                    let mut edited = mask.clone();
                    if edited.remove_point(index) {
                        actions.push(EditorAction::Apply(Command::SetMask {
                            id,
                            index: m,
                            mask: edited,
                        }));
                    }
                }
                let fill = if r.hovered() || r.dragged() {
                    colour
                } else {
                    Color32::TRANSPARENT
                };
                let square = Rect::from_center_size(centre, egui::Vec2::splat(POINT_RADIUS * 1.8));
                painter.rect(
                    square,
                    0.0,
                    fill,
                    Stroke::new(1.5, colour),
                    egui::StrokeKind::Middle,
                );
                if self.active == Some(handle) {
                    active_dot(&painter, centre);
                }
            }
        }

        // Double-click near an edge of the selected mask inserts a point there.
        let double_click = ui.input(|i| {
            i.pointer
                .button_double_clicked(egui::PointerButton::Primary)
                .then(|| i.pointer.interact_pos())
                .flatten()
        });
        if let Some(click) = double_click.filter(|p| rect.contains(*p) && !point_hovered)
            && let Some(mask) = s.masks.get(self.selected_mask)
            && let Some(edge) = nearest_edge(mask, click, &uv_to_screen)
            && let Some(uv) = screen_to_uv(click)
        {
            let mut edited = mask.clone();
            if edited.insert_point(edge + 1, uv) {
                let index = self.selected_mask;
                actions.push(EditorAction::Apply(Command::SetMask {
                    id,
                    index,
                    mask: edited,
                }));
            }
        }
    }
}

fn input_controls(ui: &mut egui::Ui, s: &Surface, actions: &mut Vec<EditorAction>) {
    if ui
        .add_enabled(s.input != UNIT_SQUARE, egui::Button::new("Full frame"))
        .on_hover_text("Show the whole source")
        .clicked()
    {
        actions.push(EditorAction::Apply(Command::SetInput {
            id: s.id,
            input: UNIT_SQUARE,
        }));
    }
    ui.weak(
        "The preview shows the whole source. Drag the corners to choose the part this \
         surface shows; drag inside to move it. Click another surface's region to select it.",
    );
}

/// A closed outline with a dark halo, readable over any image.
fn haloed_outline(painter: &egui::Painter, pts: &[Pos2], width: f32, colour: Color32) {
    let halo = Color32::from_black_alpha(160);
    painter.add(egui::Shape::closed_line(
        pts.to_vec(),
        Stroke::new(width + 2.0, halo),
    ));
    painter.add(egui::Shape::closed_line(
        pts.to_vec(),
        Stroke::new(width, colour),
    ));
}

/// Moves `quad` by `delta`, as far as it can go while staying inside the
/// unit square.
fn shift_inside_unit(quad: [Vec2; 4], delta: Vec2) -> [Vec2; 4] {
    let clamp = |d: f32, lo: f32, hi: f32| d.clamp(-lo, 1.0 - hi).clamp(-1.0, 1.0);
    let min = |f: fn(&Vec2) -> f32| quad.iter().map(f).fold(f32::INFINITY, f32::min);
    let max = |f: fn(&Vec2) -> f32| quad.iter().map(f).fold(f32::NEG_INFINITY, f32::max);
    let dx = clamp(delta.x, min(|v| v.x), max(|v| v.x));
    let dy = clamp(delta.y, min(|v| v.y), max(|v| v.y));
    quad.map(|v| Vec2::new(v.x + dx, v.y + dy))
}

/// Whether `p` is inside the convex quad (corners in either winding).
fn inside_quad(quad: [Pos2; 4], p: Pos2) -> bool {
    let sides: [f32; 4] = std::array::from_fn(|i| {
        let (e, q) = (quad[(i + 1) % 4] - quad[i], p - quad[i]);
        e.x * q.y - e.y * q.x
    });
    sides.iter().all(|&s| s >= 0.0) || sides.iter().all(|&s| s <= 0.0)
}

const MASK_EDGE_SAMPLES: usize = 8;
/// How close (in points) a double-click must be to an edge to add a point.
const EDGE_PICK_DISTANCE: f32 = 10.0;

/// The index of the edge (from point `i` to `i + 1`) nearest to `click` on
/// screen, if within [`EDGE_PICK_DISTANCE`].
fn nearest_edge(
    mask: &Mask,
    click: Pos2,
    uv_to_screen: &impl Fn(Vec2) -> Option<Pos2>,
) -> Option<usize> {
    let pts = mask.points();
    let mut best: Option<(usize, f32)> = None;
    for (i, &a) in pts.iter().enumerate() {
        let b = pts[(i + 1) % pts.len()];
        let samples: Vec<Pos2> = (0..=MASK_EDGE_SAMPLES)
            .filter_map(|k| uv_to_screen(a.lerp(b, k as f32 / MASK_EDGE_SAMPLES as f32)))
            .collect();
        for seg in samples.windows(2) {
            let d = distance_to_segment(click, seg[0], seg[1]);
            if d < EDGE_PICK_DISTANCE && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
    }
    best.map(|(i, _)| i)
}

fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = if ab.length_sq() > 0.0 {
        ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    p.distance(a + ab * t)
}

fn mode_label(mode: MaskMode) -> &'static str {
    match mode {
        MaskMode::Hide => "Hide inside",
        MaskMode::ShowOnly => "Show only inside",
    }
}

/// Makes the outline masks of a new surface shape.
type NewMasks = fn() -> Vec<Mask>;

/// Samples per span when drawing mesh curves in the editor.
const CURVE_SAMPLES: usize = 12;

/// Local-space polylines along the mesh's inner control rows and columns.
fn mesh_grid_lines(mesh: &Mesh) -> Vec<Vec<Vec2>> {
    let (cols, rows) = (mesh.cols(), mesh.rows());
    let nu = (cols - 1) * CURVE_SAMPLES;
    let nv = (rows - 1) * CURVE_SAMPLES;
    let mut lines = Vec::new();
    for r in 1..rows - 1 {
        let v = r as f32 / (rows - 1) as f32;
        lines.push(
            (0..=nu)
                .map(|i| mesh.eval(i as f32 / nu as f32, v))
                .collect(),
        );
    }
    for c in 1..cols - 1 {
        let u = c as f32 / (cols - 1) as f32;
        lines.push(
            (0..=nv)
                .map(|j| mesh.eval(u, j as f32 / nv as f32))
                .collect(),
        );
    }
    lines
}

/// Side-panel controls for the selected surface's mesh.
fn mesh_controls(ui: &mut egui::Ui, id: SurfaceId, mesh: &Mesh, actions: &mut Vec<EditorAction>) {
    ui.horizontal(|ui| {
        ui.label("Mesh");
        let (mut cols, mut rows) = (mesh.cols(), mesh.rows());
        let rc = ui
            .add(egui::DragValue::new(&mut cols).range(2..=MAX_POINTS))
            .on_hover_text("Control points across");
        ui.label("×");
        let rr = ui
            .add(egui::DragValue::new(&mut rows).range(2..=MAX_POINTS))
            .on_hover_text("Control points down");
        if (rc.changed() || rr.changed()) && (cols, rows) != (mesh.cols(), mesh.rows()) {
            let r = if rc.changed() { &rc } else { &rr };
            let cmd = Command::SetMesh {
                id,
                mesh: mesh.resampled(cols, rows),
            };
            actions.push(gesture(r, cmd));
        }
    });
    ui.horizontal(|ui| {
        let mut smooth = mesh.interpolation == Interpolation::Smooth;
        if ui
            .checkbox(&mut smooth, "Smooth")
            .on_hover_text("Curve smoothly through the points instead of straight between them")
            .changed()
        {
            let mut m = mesh.clone();
            m.interpolation = if smooth {
                Interpolation::Smooth
            } else {
                Interpolation::Linear
            };
            actions.push(EditorAction::Apply(Command::SetMesh { id, mesh: m }));
        }
        if ui
            .add_enabled(!mesh.is_unbent(), egui::Button::new("Flatten"))
            .on_hover_text("Put every mesh point back on an even grid")
            .clicked()
        {
            let mut m = Mesh::grid(mesh.cols(), mesh.rows());
            m.interpolation = mesh.interpolation;
            actions.push(EditorAction::Apply(Command::SetMesh { id, mesh: m }));
        }
    });
}

/// Brightness, contrast, saturation, gamma and tint for a surface.
fn color_controls(ui: &mut egui::Ui, s: &Surface, actions: &mut Vec<EditorAction>) {
    let id = s.id;
    let title = if s.color.is_identity() {
        "Colour"
    } else {
        "Colour (adjusted)"
    };
    egui::CollapsingHeader::new(title)
        .id_salt(("colour", id))
        .show(ui, |ui| {
            // Narrower than default, so the labels fit the panel.
            ui.spacing_mut().slider_width = 90.0;
            let mut color = s.color;
            let sliders: [(&str, &mut f32, std::ops::RangeInclusive<f32>); 4] = [
                ("Brightness", &mut color.brightness, ColorAdjust::BRIGHTNESS),
                ("Contrast", &mut color.contrast, ColorAdjust::CONTRAST),
                ("Saturation", &mut color.saturation, ColorAdjust::SATURATION),
                ("Gamma", &mut color.gamma, ColorAdjust::GAMMA),
            ];
            let mut changed = None;
            for (label, value, range) in sliders {
                let gamma = label == "Gamma";
                let r = ui.add(
                    egui::Slider::new(value, range)
                        .text(label)
                        .logarithmic(gamma)
                        .max_decimals(2),
                );
                if r.changed() {
                    changed = Some(r);
                }
            }
            if let Some(r) = changed {
                actions.push(gesture(&r, Command::SetColor { id, color }));
            }
            ui.horizontal(|ui| {
                let mut tint = color.tint;
                if ui.color_edit_button_srgb(&mut tint).changed() {
                    let color = ColorAdjust { tint, ..color };
                    actions.push(EditorAction::Continue(Command::SetColor { id, color }));
                }
                ui.label("Tint");
                let reset = ui.add_enabled(!s.color.is_identity(), egui::Button::new("Reset"));
                if reset.clicked() {
                    let color = ColorAdjust::default();
                    actions.push(EditorAction::Apply(Command::SetColor { id, color }));
                }
            });
        });
}

/// Master level and blackout, for every mode.
fn level_controls(ui: &mut egui::Ui, info: &EditorInfo, actions: &mut Vec<EditorAction>) {
    ui.horizontal(|ui| {
        let mut master = info.master;
        ui.spacing_mut().slider_width = 90.0;
        if ui
            .add(
                egui::Slider::new(&mut master, 0.0..=1.0)
                    .text("Master")
                    .max_decimals(2),
            )
            .changed()
        {
            actions.push(EditorAction::SetMaster(master));
        }
    });
    let label = if info.blackout {
        egui::RichText::new("BLACKOUT")
            .strong()
            .color(Color32::WHITE)
    } else {
        egui::RichText::new("Blackout")
    };
    let button = egui::Button::new(label).selected(info.blackout);
    let button = if info.blackout {
        button.fill(Color32::from_rgb(120, 20, 20))
    } else {
        button
    };
    ui.horizontal(|ui| {
        if ui
            .add(button)
            .on_hover_text("Fade the output to black and back (B)")
            .clicked()
        {
            actions.push(EditorAction::SetBlackout(!info.blackout));
        }
        if ui
            .button("Restart videos")
            .on_hover_text("Play every video from its start point, all in step (R)")
            .clicked()
        {
            actions.push(EditorAction::RestartVideos);
        }
    });
}

/// Fade time, and the automatic cycle.
fn scene_settings(
    ui: &mut egui::Ui,
    current: &SceneSettings,
    info: &EditorInfo,
    actions: &mut Vec<EditorAction>,
) {
    let mut s = *current;
    let mut changed = None;
    ui.spacing_mut().slider_width = 90.0;
    let r = ui.add(
        egui::Slider::new(&mut s.fade, SceneSettings::FADE)
            .text("Fade (s)")
            .logarithmic(true)
            .smallest_positive(0.1)
            .max_decimals(1),
    );
    if r.changed() {
        changed = Some(gesture(&r, Command::SetSceneSettings { settings: s }));
    }
    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut s.cycle, "Cycle every")
            .on_hover_text("Change scene automatically, through the ticked scenes")
            .changed()
        {
            changed = Some(EditorAction::Apply(Command::SetSceneSettings {
                settings: s,
            }));
        }
        let r = ui.add(
            egui::DragValue::new(&mut s.hold)
                .range(SceneSettings::HOLD)
                .speed(1.0)
                .suffix(" s"),
        );
        if r.changed() {
            changed = Some(gesture(&r, Command::SetSceneSettings { settings: s }));
        }
    });
    if s.cycle {
        ui.horizontal(|ui| {
            if ui.checkbox(&mut s.shuffle, "Shuffle").changed() {
                changed = Some(EditorAction::Apply(Command::SetSceneSettings {
                    settings: s,
                }));
            }
            if let Some(secs) = info.next_scene_in {
                ui.weak(format!("next in {}", format_duration(secs)));
            }
        });
    }
    if let Some(action) = changed {
        actions.push(action);
    }
}

/// Seconds as "42 s" or "3:05".
fn format_duration(secs: f32) -> String {
    let secs = secs.max(0.0).ceil() as u32;
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// The colour a surface gets when switched to a solid colour.
const DEFAULT_SOLID: [u8; 3] = [255, 255, 255];

/// A QR code, black on white with the quiet zone scanners need.
fn draw_qr(ui: &mut egui::Ui, modules: &[bool], width: usize) {
    const QUIET: usize = 4;
    let side = (width + 2 * QUIET) as f32;
    let size = 180.0_f32.min(ui.available_width());
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::WHITE);
    let cell = size / side;
    for (i, _) in modules.iter().enumerate().filter(|(_, dark)| **dark) {
        let (x, y) = ((i % width + QUIET) as f32, (i / width + QUIET) as f32);
        let min = rect.min + egui::vec2(x * cell, y * cell);
        // A hair of overlap avoids seams between modules.
        let r = egui::Rect::from_min_size(min, egui::vec2(cell + 0.5, cell + 0.5));
        painter.rect_filled(r, 0.0, Color32::BLACK);
    }
}

/// A small coloured dot: green live, amber starting, red lost. Built-in
/// sources get an empty space of the same width, so names line up.
fn status_dot(ui: &mut egui::Ui, status: Option<&SourceStatus>) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    let Some(status) = status else { return };
    let (color, text) = match status {
        SourceStatus::Live => (Color32::from_rgb(60, 190, 90), "Live".to_owned()),
        SourceStatus::Starting => (Color32::from_rgb(230, 170, 40), "Starting".to_owned()),
        SourceStatus::Lost(why) => (Color32::from_rgb(230, 60, 50), format!("Lost: {why}")),
    };
    ui.painter().circle_filled(rect.center(), 4.0, color);
    response.on_hover_text(text);
}

/// The status of a live source, and what to show while it is lost.
fn when_lost_controls(
    ui: &mut egui::Ui,
    s: &Surface,
    info: &EditorInfo,
    actions: &mut Vec<EditorAction>,
) {
    if !s.source.can_be_lost() {
        return;
    }
    let id = s.id;
    let status = (info.source_status)(&s.source);
    ui.horizontal(|ui| {
        status_dot(ui, Some(&status));
        match &status {
            SourceStatus::Live => ui.label("Live"),
            SourceStatus::Starting => ui.label("Starting…"),
            SourceStatus::Lost(why) => ui.colored_label(ui.visuals().warn_fg_color, why),
        };
    });
    let label = |w: &WhenLost| match w {
        WhenLost::Hold => "Hold last picture",
        WhenLost::Black => "Black",
        WhenLost::Show(_) => "Another source",
    };
    let mut chosen = None;
    egui::ComboBox::new(("when lost", id), "When lost")
        .selected_text(label(&s.when_lost))
        .show_ui(ui, |ui| {
            for option in [
                WhenLost::Hold,
                WhenLost::Black,
                WhenLost::Show(Source::Solid {
                    color: DEFAULT_SOLID,
                }),
            ] {
                let same = std::mem::discriminant(&option) == std::mem::discriminant(&s.when_lost);
                if ui.selectable_label(same, label(&option)).clicked() && !same {
                    chosen = Some(option);
                }
            }
        })
        .response
        .on_hover_text("What the surface shows while its source is missing or has gone away");
    if let Some(when_lost) = chosen {
        actions.push(EditorAction::Apply(Command::SetWhenLost { id, when_lost }));
    }
    if let WhenLost::Show(fallback) = &s.when_lost {
        ui.indent(("fallback", id), |ui| {
            source_picker(ui, id, fallback, SourceSlot::Fallback, info, actions);
        });
    }
}

fn source_picker(
    ui: &mut egui::Ui,
    id: SurfaceId,
    current: &Source,
    slot: SourceSlot,
    info: &EditorInfo,
    actions: &mut Vec<EditorAction>,
) {
    let main = slot == SourceSlot::Main;
    let pipewire = info.pipewire_sources;
    let label = match current {
        Source::TestPattern => "Test pattern".to_owned(),
        Source::Grid => "Grid".to_owned(),
        Source::Solid { .. } => "Solid colour".to_owned(),
        Source::Image { path } | Source::Video { path, .. } => path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        Source::PipeWire { node } => match pipewire.iter().find(|c| &c.name == node) {
            Some(c) => c.description.clone(),
            None => format!("{node} (not running)"),
        },
        Source::Camera { id } => match info.camera_sources.iter().find(|c| &c.name == id) {
            Some(c) => c.description.clone(),
            None => format!("Camera {id} (not connected)"),
        },
    };
    let mut chosen = None;
    let combo = egui::ComboBox::new((id, main), if main { "Source" } else { "Instead" })
        .selected_text(label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(*current == Source::TestPattern, "Test pattern")
                .clicked()
            {
                chosen = Some(Source::TestPattern);
            }
            if ui
                .selectable_label(*current == Source::Grid, "Grid")
                .on_hover_text("Alignment grid with lines of constant width")
                .clicked()
            {
                chosen = Some(Source::Grid);
            }
            let solid = matches!(current, Source::Solid { .. });
            if ui.selectable_label(solid, "Solid colour").clicked() && !solid {
                chosen = Some(Source::Solid {
                    color: DEFAULT_SOLID,
                });
            }
            let image = matches!(current, Source::Image { .. });
            if ui.selectable_label(image, "Image file…").clicked() {
                actions.push(EditorAction::ChooseFile(id, MediaKind::Image, slot));
            }
            let video = matches!(current, Source::Video { .. });
            if ui.selectable_label(video, "Video file…").clicked() {
                actions.push(EditorAction::ChooseFile(id, MediaKind::Video, slot));
            }
            if !pipewire.is_empty() {
                ui.separator();
                ui.weak("PipeWire");
            }
            for c in pipewire {
                let source = Source::PipeWire {
                    node: c.name.clone(),
                };
                let r = ui
                    .selectable_label(*current == source, &c.description)
                    .on_hover_text(&c.name);
                if r.clicked() {
                    chosen = Some(source);
                }
            }
            if !info.camera_sources.is_empty() {
                ui.separator();
                ui.weak("Cameras");
            }
            for c in info.camera_sources {
                let source = Source::Camera { id: c.name.clone() };
                if ui
                    .selectable_label(*current == source, &c.description)
                    .clicked()
                {
                    chosen = Some(source);
                }
            }
        });
    if let Source::Image { path } | Source::Video { path, .. } = current {
        combo.response.on_hover_text(path.display().to_string());
    }
    if let Some(source) = chosen.filter(|s| s != current) {
        actions.push(EditorAction::Apply(slot.command(id, source)));
    }
    match current {
        Source::Solid { color } => {
            ui.horizontal(|ui| {
                let mut rgb = *color;
                if ui.color_edit_button_srgb(&mut rgb).changed() {
                    let source = Source::Solid { color: rgb };
                    actions.push(EditorAction::Continue(slot.command(id, source)));
                }
                ui.label("Colour");
            });
        }
        Source::Image { .. } if ui.button("Choose another image…").clicked() => {
            actions.push(EditorAction::ChooseFile(id, MediaKind::Image, slot));
        }
        Source::Video { path, playback } => {
            if ui.button("Choose another video…").clicked() {
                actions.push(EditorAction::ChooseFile(id, MediaKind::Video, slot));
            }
            playback_controls(ui, id, slot, path, playback, actions);
        }
        _ => {}
    }
    // The main source's status is shown with "when lost".
    if !main && let SourceStatus::Lost(why) = (info.source_status)(current) {
        ui.colored_label(ui.visuals().warn_fg_color, why);
    }
}

/// Speed, start and end points, and looping of a video.
fn playback_controls(
    ui: &mut egui::Ui,
    id: SurfaceId,
    slot: SourceSlot,
    path: &std::path::Path,
    current: &Playback,
    actions: &mut Vec<EditorAction>,
) {
    let set = |playback: Playback| {
        let source = Source::Video {
            path: path.to_owned(),
            playback: playback.clamped(),
        };
        slot.command(id, source)
    };
    let title = if current.is_default() {
        "Playback"
    } else {
        "Playback (changed)"
    };
    egui::CollapsingHeader::new(title)
        .id_salt(("playback", id, slot == SourceSlot::Main))
        .show(ui, |ui| {
            ui.spacing_mut().slider_width = 90.0;
            let mut p = *current;
            let mut changed = None;
            let r = ui.add(
                egui::Slider::new(&mut p.speed, Playback::SPEED)
                    .text("Speed")
                    .logarithmic(true)
                    .max_decimals(2),
            );
            if r.changed() {
                changed = Some(r);
            }
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::DragValue::new(&mut p.start)
                        .range(0.0..=86_400.0)
                        .speed(0.05)
                        .max_decimals(2)
                        .suffix(" s"),
                );
                if r.changed() {
                    changed = Some(r);
                }
                ui.label("Start");
            });
            ui.horizontal(|ui| {
                let mut has_end = p.end.is_some();
                if ui.checkbox(&mut has_end, "End at").changed() {
                    let mut q = p;
                    q.end = has_end.then_some(p.start + 10.0);
                    actions.push(EditorAction::Apply(set(q)));
                }
                if let Some(end) = &mut p.end {
                    let r = ui.add(
                        egui::DragValue::new(end)
                            .range(0.0..=86_400.0)
                            .speed(0.05)
                            .max_decimals(2)
                            .suffix(" s"),
                    );
                    if r.changed() {
                        changed = Some(r);
                    }
                }
            });
            ui.horizontal(|ui| {
                let mut looping = p.looping;
                ui.selectable_value(&mut looping, true, "Loop");
                ui.selectable_value(&mut looping, false, "Play once")
                    .on_hover_text(
                        "Play to the end, then hold the last frame. Restart videos plays it again.",
                    );
                if looping != p.looping {
                    let mut q = p;
                    q.looping = looping;
                    actions.push(EditorAction::Apply(set(q)));
                }
            });
            if !current.is_default() && ui.button("Reset").clicked() {
                actions.push(EditorAction::Apply(set(Playback::default())));
            }
            if let Some(r) = changed {
                actions.push(gesture(&r, set(p)));
            }
        });
}

/// The largest rectangle with the given aspect ratio centred in `outer`.
fn fit_aspect(outer: Rect, aspect: f32) -> Rect {
    if !(aspect.is_finite() && aspect > 0.0) || outer.height() <= 0.0 {
        return outer;
    }
    let size = if outer.width() / outer.height() > aspect {
        egui::vec2(outer.height() * aspect, outer.height())
    } else {
        egui::vec2(outer.width(), outer.width() / aspect)
    };
    Rect::from_center_size(outer.center(), size)
}

/// First frame of a drag starts an undo step; later frames continue it.
fn gesture(r: &egui::Response, cmd: Command) -> EditorAction {
    if r.dragged() && !r.drag_started() {
        EditorAction::Continue(cmd)
    } else {
        EditorAction::Apply(cmd)
    }
}

fn file_bar(ui: &mut egui::Ui, info: &EditorInfo, requests: &mut Vec<EditorAction>) {
    let title = if info.dirty {
        format!("{} •", info.project_name)
    } else {
        info.project_name.to_owned()
    };
    ui.heading(title).on_hover_text(if info.dirty {
        "Unsaved changes (an autosave is kept)"
    } else {
        "Saved"
    });
    ui.horizontal_wrapped(|ui| {
        for (label, action) in [
            ("New", EditorAction::New),
            ("Open…", EditorAction::Open),
            ("Save", EditorAction::Save),
            ("Save as…", EditorAction::SaveAs),
        ] {
            let replaces = matches!(action, EditorAction::New | EditorAction::Open);
            if replaces && info.show_mode {
                continue;
            }
            if ui.button(label).clicked() {
                requests.push(action);
            }
        }
    });
}

/// Scene keys, outside text fields: 1 to 9 recall the first nine scenes,
/// Page Down and Page Up change to the next or previous one, B toggles
/// the blackout and R restarts the videos together.
fn scene_keys(
    ctx: &egui::Context,
    project: &Project,
    info: &EditorInfo,
    actions: &mut Vec<EditorAction>,
) {
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    const DIGITS: [Key; 9] = [
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ];
    ctx.input(|i| {
        for event in &i.events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if modifiers.command || modifiers.alt {
                continue;
            }
            if let Some(n) = DIGITS.iter().position(|d| d == key) {
                if let Some(scene) = project.scenes.get(n) {
                    actions.push(EditorAction::RecallScene(scene.id));
                }
            } else if *key == Key::PageDown {
                actions.push(EditorAction::StepScene(1));
            } else if *key == Key::PageUp {
                actions.push(EditorAction::StepScene(-1));
            } else if *key == Key::B && !modifiers.shift {
                actions.push(EditorAction::SetBlackout(!info.blackout));
            } else if *key == Key::R && !modifiers.shift {
                actions.push(EditorAction::RestartVideos);
            }
        }
    });
}

fn shortcuts(
    ctx: &egui::Context,
    show_mode: bool,
    actions: &mut Vec<EditorAction>,
    file_requests: &mut Vec<EditorAction>,
) {
    let redo_shift = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    let redo_y = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
    let undo = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
    ctx.input_mut(|i| {
        // Check the more specific shortcut first: Cmd+Shift+Z also matches Cmd+Z.
        // Show mode has no undo: it could change the mapping.
        if i.consume_shortcut(&redo_shift) || i.consume_shortcut(&redo_y) {
            if !show_mode {
                actions.push(EditorAction::Redo);
            }
        } else if i.consume_shortcut(&undo) && !show_mode {
            actions.push(EditorAction::Undo);
        }
        let shift_s = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let file_keys = [
            (shift_s, EditorAction::SaveAs),
            (
                KeyboardShortcut::new(Modifiers::COMMAND, Key::S),
                EditorAction::Save,
            ),
            (
                KeyboardShortcut::new(Modifiers::COMMAND, Key::O),
                EditorAction::Open,
            ),
            (
                KeyboardShortcut::new(Modifiers::COMMAND, Key::N),
                EditorAction::New,
            ),
        ];
        // Most specific first: Cmd+Shift+S also matches Cmd+S.
        for (shortcut, action) in file_keys {
            if i.consume_shortcut(&shortcut) {
                let replaces = matches!(action, EditorAction::New | EditorAction::Open);
                if !(show_mode && replaces) {
                    file_requests.push(action);
                }
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_region_helpers() {
        let sq = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)].map(|(x, y)| Pos2::new(x, y));
        assert!(inside_quad(sq, Pos2::new(5.0, 5.0)));
        assert!(!inside_quad(sq, Pos2::new(11.0, 5.0)));
        let half = UNIT_SQUARE.map(|v| v * 0.5);
        let moved = shift_inside_unit(half, Vec2::new(0.8, -0.2));
        assert_eq!(moved[2], Vec2::new(1.0, 0.5));
        assert_eq!(moved[0], Vec2::new(0.5, 0.0));
    }

    #[test]
    fn segment_distance() {
        let (a, b) = (Pos2::new(0.0, 0.0), Pos2::new(10.0, 0.0));
        assert_eq!(distance_to_segment(Pos2::new(5.0, 3.0), a, b), 3.0);
        assert_eq!(distance_to_segment(Pos2::new(-4.0, 3.0), a, b), 5.0);
    }

    #[test]
    fn fit_aspect_letterboxes() {
        let outer = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 100.0));
        let r = fit_aspect(outer, 1.0);
        assert_eq!(r.size(), egui::vec2(100.0, 100.0));
        assert_eq!(r.center(), outer.center());
        let r = fit_aspect(outer, 4.0);
        assert_eq!(r.size(), egui::vec2(200.0, 50.0));
    }
}
