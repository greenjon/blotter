//! Project files: JSON with a format version, written atomically so a power
//! cut mid-save leaves the previous file intact.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Project;

/// File name extension for project files, without the dot.
pub const EXTENSION: &str = "blotter";

/// The format version this build writes. Bump it when an old build could
/// misread a new file, and add a migration in [`from_json`].
const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
struct FileContents {
    /// Format version. Doubles as a marker that this is a Blotter project.
    blotter_project: u32,
    project: Project,
}

#[derive(Debug)]
pub enum FileError {
    Io(std::io::Error),
    /// Not JSON, or not a Blotter project.
    Invalid(String),
    /// Written by a newer Blotter with a format this build doesn't know.
    TooNew(u32),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Invalid(e) => write!(f, "not a valid Blotter project: {e}"),
            Self::TooNew(v) => write!(
                f,
                "made by a newer version of Blotter (format {v}, this version reads up to {FORMAT})"
            ),
        }
    }
}

impl std::error::Error for FileError {}

impl From<std::io::Error> for FileError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub fn to_json(project: &Project) -> String {
    let contents = FileContents {
        blotter_project: FORMAT,
        project: project.clone(),
    };
    serde_json::to_string_pretty(&contents).expect("projects always serialize")
}

pub fn from_json(text: &str) -> Result<Project, FileError> {
    #[derive(Deserialize)]
    struct Header {
        blotter_project: u32,
    }
    let header: Header =
        serde_json::from_str(text).map_err(|e| FileError::Invalid(e.to_string()))?;
    if header.blotter_project > FORMAT {
        return Err(FileError::TooNew(header.blotter_project));
    }
    let contents: FileContents =
        serde_json::from_str(text).map_err(|e| FileError::Invalid(e.to_string()))?;
    Ok(contents.project)
}

pub fn load(path: &Path) -> Result<Project, FileError> {
    from_json(&std::fs::read_to_string(path)?)
}

pub fn save(path: &Path, project: &Project) -> Result<(), FileError> {
    write_atomically(path, to_json(project).as_bytes())?;
    Ok(())
}

/// Writes `bytes` to a temporary file next to `path`, flushes it to disk, then
/// renames it over `path`. Readers see either the old file or the new one.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp: PathBuf = path.with_file_name(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Source};

    fn sample() -> Project {
        let mut p = Project::with_default_surface();
        Command::NewSurface {
            name: "Two".into(),
            masks: vec![],
        }
        .apply(&mut p)
        .unwrap();
        let id = p.surfaces[1].id;
        let source = Source::PipeWire { node: "cam".into() };
        Command::SetSource { id, source }.apply(&mut p).unwrap();
        let when_lost = crate::WhenLost::Show(Source::Solid { color: [1, 2, 3] });
        Command::SetWhenLost { id, when_lost }
            .apply(&mut p)
            .unwrap();
        p
    }

    #[test]
    fn when_lost_is_left_out_unless_set() {
        let json = to_json(&sample());
        assert_eq!(json.matches("when_lost").count(), 1);
    }

    #[test]
    fn round_trip() {
        let p = sample();
        assert_eq!(from_json(&to_json(&p)).unwrap(), p);
    }

    #[test]
    fn ids_stay_unique_after_reload() {
        let mut p = from_json(&to_json(&sample())).unwrap();
        let existing: Vec<_> = p.surfaces.iter().map(|s| s.id).collect();
        assert!(!existing.contains(&p.allocate_id()));
    }

    #[test]
    fn rejects_other_json_and_newer_formats() {
        assert!(matches!(
            from_json("{\"surfaces\": []}"),
            Err(FileError::Invalid(_))
        ));
        assert!(matches!(from_json("not json"), Err(FileError::Invalid(_))));
        let newer = to_json(&sample()).replace("\"blotter_project\": 1", "\"blotter_project\": 99");
        assert!(matches!(from_json(&newer), Err(FileError::TooNew(99))));
    }

    #[test]
    fn save_and_load_file() {
        let dir = std::env::temp_dir().join(format!("blotter-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.blotter");
        let p = sample();
        save(&path, &p).unwrap();
        save(&path, &p).unwrap(); // overwriting works too
        assert_eq!(load(&path).unwrap(), p);
        assert!(!dir.join("show.blotter.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
