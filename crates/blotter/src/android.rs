//! The projector output on Android: a second display (HDMI, USB-C, or
//! wireless), shown through Android's Presentation API.
//!
//! `BlotterActivity.java` puts a `Presentation` with a full-screen
//! `SurfaceView` on the first presentation display whenever there is one,
//! and hands its surface here through JNI. The event loop picks the change
//! up and makes a GL surface for it.
//!
//! The Java side runs on Android's UI thread. When a surface is about to go
//! (the display is unplugged), Android requires that nothing draws to it
//! after `surfaceDestroyed` returns, so that call waits until the event loop
//! has dropped its GL surface.

use std::ffi::CStr;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use jni_sys::{JNIEnv, jclass, jint, jobject, jstring};
use ndk::native_window::NativeWindow;
use winit::dpi::PhysicalSize;

/// The second display's window, kept alive with its GL surface.
pub struct OutputWindow {
    // Held for its reference to the native window.
    #[allow(dead_code)]
    pub native: NativeWindow,
    pub size: PhysicalSize<u32>,
    pub name: String,
}

struct Slot {
    window: Option<(NativeWindow, PhysicalSize<u32>, String)>,
    /// Counts changes, so the event loop sees each one.
    generation: u64,
    /// The event loop has a GL surface on the window.
    attached: bool,
    wake: Option<Box<dyn Fn() + Send>>,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot {
    window: None,
    generation: 0,
    attached: false,
    wake: None,
});
static DETACHED: Condvar = Condvar::new();

fn slot() -> std::sync::MutexGuard<'static, Slot> {
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called (from the UI thread) whenever the output changes.
pub fn set_waker(wake: impl Fn() + Send + 'static) {
    slot().wake = Some(Box::new(wake));
}

/// The current change count, and the output window if there is one.
pub fn current() -> (u64, Option<OutputWindow>) {
    let s = slot();
    let window = s.window.as_ref().map(|(native, size, name)| OutputWindow {
        native: native.clone(),
        size: *size,
        name: name.clone(),
    });
    (s.generation, window)
}

/// Records whether the event loop has a GL surface on the output window.
pub fn set_attached(attached: bool) {
    slot().attached = attached;
    if !attached {
        DETACHED.notify_all();
    }
}

fn changed(mut s: std::sync::MutexGuard<'_, Slot>) -> std::sync::MutexGuard<'_, Slot> {
    s.generation += 1;
    if let Some(wake) = &s.wake {
        wake();
    }
    s
}

/// `BlotterActivity.nativeOutputSurface(Surface, int, int, String)`: the
/// second display's surface is ready, or changed size.
///
/// # Safety
/// Called by the JVM with valid references.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_io_github_greenjon_blotter_BlotterActivity_nativeOutputSurface(
    env: *mut JNIEnv,
    _class: jclass,
    surface: jobject,
    width: jint,
    height: jint,
    name: jstring,
) {
    // SAFETY: the JVM passes a valid env and Surface.
    let Some(window) = (unsafe { NativeWindow::from_surface(env, surface) }) else {
        log::error!("output: no native window for the surface");
        return;
    };
    // SAFETY: as above; the string is released before returning.
    let name = unsafe { java_string(env, name) }.unwrap_or_else(|| "Second display".into());
    let size = PhysicalSize::new(width.max(1) as u32, height.max(1) as u32);
    log::info!("output: {name} ready, {}×{}", size.width, size.height);
    let mut s = slot();
    s.window = Some((window, size, name));
    drop(changed(s));
}

/// `BlotterActivity.nativeOutputSurfaceDestroyed()`: the surface is going
/// away. Waits (a little) for the event loop to stop using it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_greenjon_blotter_BlotterActivity_nativeOutputSurfaceDestroyed(
    _env: *mut JNIEnv,
    _class: jclass,
) {
    log::info!("output: display surface going away");
    let mut s = slot();
    s.window = None;
    let s = changed(s);
    let (_s, timeout) = DETACHED
        .wait_timeout_while(s, Duration::from_secs(2), |s| s.attached)
        .unwrap_or_else(|e| e.into_inner());
    if timeout.timed_out() {
        log::warn!("output: the surface went before drawing stopped");
    }
}

/// A Java string as Rust's.
///
/// # Safety
/// `env` and `text` must be valid.
unsafe fn java_string(env: *mut JNIEnv, text: jstring) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: a valid JNIEnv's function table, used as JNI specifies.
    unsafe {
        let f = &**env;
        let chars = (f.GetStringUTFChars?)(env, text, std::ptr::null_mut());
        if chars.is_null() {
            return None;
        }
        let out = CStr::from_ptr(chars).to_string_lossy().into_owned();
        (f.ReleaseStringUTFChars?)(env, text, chars);
        Some(out)
    }
}
