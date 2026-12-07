//! `--supervise`: runs Blotter as a child process and starts it again if it
//! crashes, so an unattended show comes back by itself. The child resumes
//! the autosaved session, output and scene included.
//!
//! Quitting normally (closing the editor) ends supervision, as does the
//! child being stopped on purpose (SIGTERM, SIGINT or SIGHUP, as at logout).
//! A child that fails straight away, such as at boot before the display is
//! ready, is retried with a growing pause.
//!
//! Only the first run gets the command line's project, scene and so on.
//! Restarts resume the autosaved session instead, which holds everything
//! that happened since (edits, the scene, show mode, the output).

use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

/// A run shorter than this counts as failing at start.
const QUICK_FAILURE: Duration = Duration::from_secs(10);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// Runs the current executable with `args` until it quits normally.
/// Returns the exit code to end with.
pub fn run(mut args: Vec<String>) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            log::error!("cannot find the Blotter executable: {e}");
            return 1;
        }
    };
    let mut pause = FIRST_PAUSE;
    loop {
        let started = Instant::now();
        let status = match Command::new(&exe).args(&args).status() {
            Ok(s) => s,
            Err(e) => {
                log::error!("cannot start Blotter: {e}");
                return 1;
            }
        };
        if !should_restart(status) {
            log::info!("Blotter quit ({status}); not restarting");
            return status.code().unwrap_or(0);
        }
        if started.elapsed() >= QUICK_FAILURE {
            pause = FIRST_PAUSE;
        }
        log::warn!("Blotter stopped ({status}); restarting in {pause:?}");
        std::thread::sleep(pause);
        pause = (pause * 2).min(LONGEST_PAUSE);
        args = restart_args(&args);
    }
}

/// The arguments for a restart: only how to run, not what to open.
fn restart_args(args: &[String]) -> Vec<String> {
    args.iter().filter(|a| *a == "--gles").cloned().collect()
}

fn should_restart(status: ExitStatus) -> bool {
    if status.success() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // SIGHUP, SIGINT, SIGTERM: someone stopped it on purpose.
        if matches!(status.signal(), Some(1 | 2 | 15)) {
            return false;
        }
    }
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn restarts_crashes_only() {
        assert!(!should_restart(ExitStatus::from_raw(0)));
        assert!(should_restart(ExitStatus::from_raw(101 << 8))); // panic
        assert!(should_restart(ExitStatus::from_raw(6))); // SIGABRT
        assert!(should_restart(ExitStatus::from_raw(11))); // SIGSEGV
        assert!(!should_restart(ExitStatus::from_raw(15))); // SIGTERM
    }

    #[test]
    fn restarts_resume_the_session() {
        let args: Vec<String> = ["--project", "a.blotter", "--gles", "--scene", "2"]
            .map(String::from)
            .into();
        assert_eq!(restart_args(&args), ["--gles"]);
    }
}
