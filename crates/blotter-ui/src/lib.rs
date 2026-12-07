//! The egui editor. It reads the [`Project`] and returns [`EditorAction`]s;
//! it never changes the project or touches GL state itself.

use blotter_core::{Command, Project, SurfaceId, Vec2};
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
}

/// Read-only facts the host shows in the editor.
pub struct EditorInfo<'a> {
    pub can_undo: bool,
    pub can_redo: bool,
    /// Shown at the bottom of the side panel, e.g. the GL version.
    pub status: &'a str,
}

#[derive(Default)]
pub struct Editor {
    selected: Option<SurfaceId>,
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

        shortcuts(ui.ctx(), &mut actions);

        egui::Panel::left("surfaces")
            .resizable(true)
            .show(ui, |ui| {
                self.side_panel(ui, project, info, &mut actions);
            });

        let preview = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                let rect = ui.max_rect();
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
        ui.heading("Blotter");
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
            if ui.button("Remove surface").clicked() {
                actions.push(EditorAction::Apply(Command::RemoveSurface { id }));
            }
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.small(info.status);
        });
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

/// First frame of a drag starts an undo step; later frames continue it.
fn gesture(r: &egui::Response, cmd: Command) -> EditorAction {
    if r.dragged() && !r.drag_started() {
        EditorAction::Continue(cmd)
    } else {
        EditorAction::Apply(cmd)
    }
}

fn shortcuts(ctx: &egui::Context, actions: &mut Vec<EditorAction>) {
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
    });
}
