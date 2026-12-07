//! The open project as a document: its file, unsaved changes, file dialogs,
//! and autosave.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use blotter_core::file::{self, FileError};
use blotter_core::{History, Project, Source, WhenLost};
use blotter_ui::{EditorAction, MediaKind, SourceSlot};

use crate::session::SessionState;
use crate::{Dialog, Running};

/// How long edits must pause before an autosave, so a drag doesn't write
/// the file on every frame.
const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);

/// Image types the image source can read.
#[cfg(not(target_os = "android"))]
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];
/// Common video containers. What plays depends on the installed GStreamer
/// plugins; "All files" in the dialog covers the rest.
#[cfg(not(target_os = "android"))]
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mpg", "mpeg", "ts", "ogv",
];

impl Running {
    /// Records that the project or the session state changed.
    pub(crate) fn mark_changed(&mut self) {
        self.rev += 1;
        self.last_change = Instant::now();
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.saved_rev != Some(self.rev)
    }

    pub(crate) fn project_name(&self) -> String {
        let Some(path) = self.project_path.as_deref() else {
            return "Untitled".to_owned();
        };
        let name = file_name(path);
        let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy());
        stem.map_or_else(|| name.clone(), |s| s.into_owned())
    }

    /// Handles New, Open, Save and Save as from the editor.
    pub(crate) fn file_action(&mut self, action: EditorAction) {
        match action {
            EditorAction::New => {
                self.replace_project(Project::with_default_surface(), None);
                log::info!("new project");
            }
            EditorAction::Open => self.start_dialog(Dialog::Open),
            EditorAction::Save => match self.project_path.clone() {
                Some(path) => self.save_to(path),
                None => self.start_dialog(Dialog::SaveAs),
            },
            EditorAction::SaveAs => self.start_dialog(Dialog::SaveAs),
            EditorAction::ChooseFile(id, kind, slot) => {
                self.start_dialog(Dialog::Media(id, kind, slot));
            }
            _ => {}
        }
    }

    fn replace_project(&mut self, project: Project, path: Option<PathBuf>) {
        self.project = project;
        self.history = History::default();
        self.project_path = path;
        self.mark_changed();
        self.saved_rev = Some(self.rev);
    }

    /// Shows Android's file picker. The app goes to the background while it
    /// is up; the answer comes back through [`crate::android`].
    #[cfg(target_os = "android")]
    fn start_dialog(&mut self, kind: Dialog) {
        if let Dialog::Media(_, MediaKind::Video, _) = kind {
            self.notify("Video files are not available on Android yet".into());
            return;
        }
        let file_name = format!("{}.{}", self.project_name(), file::EXTENSION);
        if let Err(e) = crate::android::pick_file(kind, &file_name) {
            self.notify(e);
        }
    }

    /// Shows a file dialog without blocking the event loop, so the output keeps
    /// playing while it is open. The answer arrives as [`UserEvent::DialogClosed`].
    #[cfg(not(target_os = "android"))]
    fn start_dialog(&mut self, kind: Dialog) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let mut dialog = rfd::FileDialog::new();
        dialog = match kind {
            Dialog::Media(_, MediaKind::Image, _) => dialog.add_filter("Images", IMAGE_EXTENSIONS),
            Dialog::Media(_, MediaKind::Video, _) => dialog
                .add_filter("Videos", VIDEO_EXTENSIONS)
                .add_filter("All files", &["*"]),
            _ => dialog.add_filter("Blotter project", &[file::EXTENSION]),
        };
        if let Some(dir) = self.project_path.as_deref().and_then(Path::parent) {
            dialog = dialog.set_directory(dir);
        }
        let file_name = format!("{}.{}", self.project_name(), file::EXTENSION);
        let proxy = self.proxy.clone();
        let run = move || {
            let path = match kind {
                Dialog::Open => dialog.set_title("Open project").pick_file(),
                Dialog::Media(_, MediaKind::Image, _) => {
                    dialog.set_title("Choose image").pick_file()
                }
                Dialog::Media(_, MediaKind::Video, _) => {
                    dialog.set_title("Choose video").pick_file()
                }
                Dialog::SaveAs => dialog
                    .set_title("Save project as")
                    .set_file_name(file_name)
                    .save_file(),
            };
            let _ = proxy.send_event(crate::UserEvent::DialogClosed(kind, path));
        };
        // macOS requires dialogs on the main thread; elsewhere a thread keeps
        // rendering going while the dialog is up.
        if cfg!(target_os = "macos") {
            run();
        } else {
            std::thread::spawn(run);
        }
    }

    pub(crate) fn dialog_closed(&mut self, kind: Dialog, path: Option<PathBuf>) {
        self.dialog_open = false;
        let Some(path) = path else { return };
        match kind {
            Dialog::Open => match load_project(&path) {
                Ok(project) => {
                    log::info!("opened {}", path.display());
                    self.replace_project(project, Some(path));
                    self.notice = None;
                }
                Err(e) => self.notify(format!("Could not open {}: {e}", file_name(&path))),
            },
            Dialog::Media(id, kind, slot) => {
                let current = self.project.surface(id).and_then(|s| match slot {
                    SourceSlot::Main => Some(&s.source),
                    SourceSlot::Fallback => match &s.when_lost {
                        WhenLost::Show(other) => Some(other),
                        _ => None,
                    },
                });
                let source = match kind {
                    MediaKind::Image => Source::Image { path },
                    MediaKind::Video => Source::Video {
                        path,
                        // Keep the playback settings when changing file.
                        playback: match current {
                            Some(Source::Video { playback, .. }) => *playback,
                            _ => Default::default(),
                        },
                    },
                };
                let rest = self.apply(vec![EditorAction::Apply(slot.command(id, source))]);
                debug_assert!(rest.is_empty());
            }
            Dialog::SaveAs => {
                let path = if path.extension().is_some() || is_uri(&path) {
                    path
                } else {
                    path.with_extension(file::EXTENSION)
                };
                self.save_to(path);
            }
        }
    }

    fn save_to(&mut self, path: PathBuf) {
        match save_project(&path, &self.project) {
            Ok(()) => {
                log::info!("saved {}", path.display());
                self.project_path = Some(path);
                self.saved_rev = Some(self.rev);
                // The session must learn the new file name and clean state.
                self.autosaved_rev = None;
                self.notice = None;
            }
            Err(e) => self.notify(format!("Could not save {}: {e}", file_name(&path))),
        }
    }

    pub(crate) fn notify(&mut self, message: String) {
        log::error!("{message}");
        self.notice = Some(message);
    }

    /// When the next autosave should happen, if one is pending.
    pub(crate) fn autosave_due(&self) -> Option<Instant> {
        self.session.as_ref()?;
        (self.autosaved_rev != Some(self.rev)).then(|| self.last_change + AUTOSAVE_DELAY)
    }

    /// Writes the autosave and session state if they are out of date.
    pub(crate) fn autosave(&mut self) {
        let Some(session) = &self.session else { return };
        if self.autosaved_rev == Some(self.rev) {
            return;
        }
        let state = SessionState {
            project_path: self.project_path.clone(),
            dirty: self.is_dirty(),
            output_monitor: self
                .output
                .as_ref()
                .and_then(|o| self.monitors.get(o.monitor))
                .and_then(|m| m.name()),
            show_mode: self.show_mode,
            active_scene: self.live.active_scene,
            master: self.live.master,
        };
        match session.save(&self.project, &state) {
            Ok(()) => {
                log::debug!("autosaved to {}", session.dir().display());
                self.autosaved_rev = Some(self.rev);
            }
            Err(e) => {
                // Retry after the next change rather than every frame.
                log::error!("autosave failed: {e}");
                self.autosaved_rev = Some(self.rev);
            }
        }
    }

    pub(crate) fn update_title(&mut self) {
        let dirty = if self.is_dirty() { " •" } else { "" };
        let title = format!("{}{dirty} — Blotter", self.project_name());
        if title != self.title {
            self.editor_window.window.set_title(&title);
            self.title = title;
        }
    }
}

/// A project file's name, for showing: the file name of a path, or what
/// Android's picker called a content URI.
fn file_name(path: &Path) -> String {
    #[cfg(target_os = "android")]
    if let Some(uri) = crate::android::content_uri(path) {
        return crate::android::uri_name(uri).unwrap_or_else(|| "project".to_owned());
    }
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The path is an Android content URI, not a file path.
fn is_uri(path: &Path) -> bool {
    #[cfg(target_os = "android")]
    return crate::android::content_uri(path).is_some();
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
        false
    }
}

fn load_project(path: &Path) -> Result<Project, FileError> {
    #[cfg(target_os = "android")]
    if let Some(uri) = crate::android::content_uri(path) {
        use std::io::Read;
        let mut text = String::new();
        crate::android::open_uri(uri, "r")?.read_to_string(&mut text)?;
        return file::from_json(&text);
    }
    file::load(path)
}

fn save_project(path: &Path, project: &Project) -> Result<(), FileError> {
    #[cfg(target_os = "android")]
    if let Some(uri) = crate::android::content_uri(path) {
        use std::io::Write;
        let mut f = crate::android::open_uri(uri, "wt")?;
        f.write_all(file::to_json(project).as_bytes())?;
        f.sync_all()?;
        return Ok(());
    }
    file::save(path, project)
}
