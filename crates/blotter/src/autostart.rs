//! "Start at login": registers Blotter with the desktop so it starts when
//! the user logs in, under `--supervise` so it also restarts after a crash.
//! With no other arguments it resumes the last session, output included.
//!
//! - Linux and other XDG desktops: `~/.config/autostart/blotter.desktop`
//! - macOS: a LaunchAgent in `~/Library/LaunchAgents`
//! - Windows: the `Run` key under `HKEY_CURRENT_USER`

/// Whether Blotter is set to start at login, or `None` if this platform
/// isn't supported.
pub fn enabled() -> Option<bool> {
    imp::enabled()
}

/// Turns starting at login on or off.
pub fn set(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    imp::set(enabled, &exe)
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::path::{Path, PathBuf};

    fn file() -> Option<PathBuf> {
        Some(
            dirs::config_dir()?
                .join("autostart")
                .join("blotter.desktop"),
        )
    }

    pub fn enabled() -> Option<bool> {
        Some(file()?.is_file())
    }

    pub fn set(enabled: bool, exe: &Path) -> Result<(), String> {
        let file = file().ok_or("no config folder")?;
        if !enabled {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&file, desktop_entry(exe)).map_err(|e| e.to_string())
    }

    pub(super) fn desktop_entry(exe: &Path) -> String {
        // Exec quoting: the path in double quotes, with \ " ` $ escaped.
        let mut quoted = String::new();
        for c in exe.to_string_lossy().chars() {
            if matches!(c, '\\' | '"' | '`' | '$') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Blotter\n\
             Comment=Projection mapping: resume the last show\n\
             Exec=\"{quoted}\" --supervise\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n"
        )
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::{Path, PathBuf};

    const LABEL: &str = "io.github.greenjon.blotter";

    fn file() -> Option<PathBuf> {
        Some(
            dirs::home_dir()?
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        )
    }

    pub fn enabled() -> Option<bool> {
        Some(file()?.is_file())
    }

    pub fn set(enabled: bool, exe: &Path) -> Result<(), String> {
        let file = file().ok_or("no home folder")?;
        if !enabled {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let exe = exe
            .to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{exe}</string><string>--supervise</string></array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#
        );
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&file, plist).map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    /// Don't flash a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn reg(args: &[&str]) -> std::io::Result<std::process::Output> {
        Command::new("reg")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }

    pub fn enabled() -> Option<bool> {
        Some(reg(&["query", KEY, "/v", "Blotter"]).ok()?.status.success())
    }

    pub fn set(enabled: bool, exe: &Path) -> Result<(), String> {
        let out = if enabled {
            let value = format!("\"{}\" --supervise", exe.display());
            reg(&[
                "add", KEY, "/v", "Blotter", "/t", "REG_SZ", "/d", &value, "/f",
            ])
        } else {
            reg(&["delete", KEY, "/v", "Blotter", "/f"])
        }
        .map_err(|e| e.to_string())?;
        if out.status.success() || !enabled {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::path::Path;

    pub fn enabled() -> Option<bool> {
        None
    }

    pub fn set(_enabled: bool, _exe: &Path) -> Result<(), String> {
        Err("not supported on this platform".into())
    }
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    #[test]
    fn exec_line_is_quoted() {
        let entry = super::imp::desktop_entry(std::path::Path::new("/opt/my \"apps\"/blotter"));
        assert!(entry.contains(r#"Exec="/opt/my \"apps\"/blotter" --supervise"#));
    }
}
