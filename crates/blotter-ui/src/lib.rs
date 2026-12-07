//! The egui editor. It reads the [`Project`] and returns [`EditorAction`]s;
//! it never changes the project or touches GL state itself.

use blotter_core::{Command, Project, Source, SurfaceId, Vec2};
use egui::{Color32, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Sense, Stroke};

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
}

/// A selectable live video source.
pub struct SourceChoice {
    /// Identifier stored in the project (PipeWire: `node.name`).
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
    /// Names of the connected monitors, by index.
    pub monitors: &'a [String],
    /// The monitor the output window is open on, if it is open.
    pub output_monitor: Option<usize>,
    /// Width / height of the output. The preview keeps this aspect ratio.
    pub output_aspect: f32,
    /// File name of the project, or "Untitled".
    pub project_name: &'a str,
    /// The project has changes that are not saved to its file.
    pub dirty: bool,
    /// A message for the user, such as a failed save.
    pub notice: Option<&'a str>,
}

/// An action waiting for "discard unsaved changes?" confirmation.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    New,
    Open,
}

#[derive(Default)]
pub struct Editor {
    selected: Option<SurfaceId>,
    monitor_choice: usize,
    confirm: Option<Pending>,
}

const HANDLE_RADIUS: f32 = 7.0;

impl Editor {
    /// Builds the editor UI. Returns the actions to apply and the rectangle
    /// (in egui points) where the host should draw the output preview.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        info: &EditorInfo,
    ) -> (Vec<EditorAction>, Rect) {
        let mut actions = Vec::new();

        if self.selected.and_then(|id| project.surface(id)).is_none() {
            self.selected = project.surfaces.last().map(|s| s.id);
        }

        let mut file_requests = Vec::new();
        shortcuts(ui.ctx(), &mut actions, &mut file_requests);

        egui::Panel::left("surfaces")
            .resizable(true)
            .show(ui, |ui| {
                file_bar(ui, info, &mut file_requests);
                ui.separator();
                self.side_panel(ui, project, info, &mut actions);
            });

        for request in file_requests {
            match request {
                EditorAction::New if info.dirty => self.confirm = Some(Pending::New),
                EditorAction::Open if info.dirty => self.confirm = Some(Pending::Open),
                other => actions.push(other),
            }
        }
        self.confirm_dialog(ui, &mut actions);

        let preview = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                let rect = fit_aspect(ui.max_rect().shrink(8.0), info.output_aspect);
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, Color32::from_gray(70)),
                    egui::StrokeKind::Outside,
                );
                self.handles(ui, rect, project, &mut actions);
                rect
            })
            .inner;

        (actions, preview)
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

        ui.label("Surfaces");
        for s in project.surfaces.iter().rev() {
            ui.horizontal(|ui| {
                let mut visible = s.visible;
                if ui.checkbox(&mut visible, "").changed() {
                    actions.push(EditorAction::Apply(Command::SetVisible {
                        id: s.id,
                        visible,
                    }));
                }
                if ui
                    .selectable_label(self.selected == Some(s.id), &s.name)
                    .clicked()
                {
                    self.selected = Some(s.id);
                }
            });
        }
        if ui.button("Add surface").clicked() {
            let name = format!("Surface {}", project.surfaces.len() + 1);
            actions.push(EditorAction::Apply(Command::NewSurface { name }));
        }
        ui.separator();

        if let Some(s) = self.selected.and_then(|id| project.surface(id)) {
            let id = s.id;
            let mut name = s.name.clone();
            if ui.text_edit_singleline(&mut name).changed() {
                actions.push(EditorAction::Continue(Command::Rename { id, name }));
            }
            let mut opacity = s.opacity;
            let r = ui.add(egui::Slider::new(&mut opacity, 0.0..=1.0).text("Opacity"));
            if r.changed() {
                actions.push(gesture(&r, Command::SetOpacity { id, opacity }));
            }
            source_picker(ui, id, &s.source, info.pipewire_sources, actions);
            if ui.button("Remove surface").clicked() {
                actions.push(EditorAction::Apply(Command::RemoveSurface { id }));
            }
        }
        ui.separator();
        self.output_controls(ui, info, actions);

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.small(info.status);
        });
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

    /// Outlines and draggable corner handles drawn over the preview.
    fn handles(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        project: &Project,
        actions: &mut Vec<EditorAction>,
    ) {
        let to_screen = |p: Vec2| rect.min + egui::vec2(p.x * rect.width(), p.y * rect.height());
        let from_screen = |p: Pos2| {
            let n = (p - rect.min) / rect.size();
            Vec2::new(n.x, n.y)
        };
        let painter = ui.painter_at(rect);

        // Selected surface last, so its handles win when they overlap others.
        let mut order: Vec<_> = project.surfaces.iter().filter(|s| s.visible).collect();
        order.sort_by_key(|s| Some(s.id) == self.selected);

        for s in order {
            let selected = Some(s.id) == self.selected;
            let colour = if selected {
                Color32::from_rgb(255, 200, 0)
            } else {
                Color32::from_gray(160)
            };
            let pts = s.corners.map(to_screen);
            painter.add(egui::Shape::closed_line(
                pts.to_vec(),
                Stroke::new(1.0, colour),
            ));

            for (corner, &centre) in pts.iter().enumerate() {
                let hit = Rect::from_center_size(centre, egui::Vec2::splat(HANDLE_RADIUS * 3.0));
                let r = ui.interact(
                    hit,
                    ui.make_persistent_id(("corner", s.id, corner)),
                    Sense::drag(),
                );
                if r.drag_started() {
                    self.selected = Some(s.id);
                }
                if r.dragged()
                    && let Some(pos) = r.interact_pointer_pos()
                {
                    let cmd = Command::SetCorner {
                        id: s.id,
                        corner,
                        pos: from_screen(pos),
                    };
                    actions.push(gesture(&r, cmd));
                }
                let fill = if r.hovered() || r.dragged() {
                    colour
                } else {
                    Color32::TRANSPARENT
                };
                painter.circle(centre, HANDLE_RADIUS, fill, Stroke::new(2.0, colour));
            }
        }
    }
}

fn source_picker(
    ui: &mut egui::Ui,
    id: SurfaceId,
    current: &Source,
    pipewire: &[SourceChoice],
    actions: &mut Vec<EditorAction>,
) {
    let label = match current {
        Source::TestPattern => "Test pattern".to_owned(),
        Source::PipeWire { node } => match pipewire.iter().find(|c| &c.name == node) {
            Some(c) => c.description.clone(),
            None => format!("{node} (not running)"),
        },
    };
    let mut chosen = None;
    egui::ComboBox::from_label("Source")
        .selected_text(label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(*current == Source::TestPattern, "Test pattern")
                .clicked()
            {
                chosen = Some(Source::TestPattern);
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
        });
    if let Some(source) = chosen.filter(|s| s != current) {
        actions.push(EditorAction::Apply(Command::SetSource { id, source }));
    }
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
            if ui.button(label).clicked() {
                requests.push(action);
            }
        }
    });
}

fn shortcuts(
    ctx: &egui::Context,
    actions: &mut Vec<EditorAction>,
    file_requests: &mut Vec<EditorAction>,
) {
    let redo_shift = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    let redo_y = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
    let undo = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
    ctx.input_mut(|i| {
        // Check the more specific shortcut first: Cmd+Shift+Z also matches Cmd+Z.
        if i.consume_shortcut(&redo_shift) || i.consume_shortcut(&redo_y) {
            actions.push(EditorAction::Redo);
        } else if i.consume_shortcut(&undo) {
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
                file_requests.push(action);
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
