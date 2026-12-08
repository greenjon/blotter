//! What Android does through `BlotterActivity.java`: the projector output
//! on a second display, and the system file picker.
//!
//! # Output
//!
//! A second display (HDMI, USB-C, or wireless) is shown through Android's
//! Presentation API.
//! `BlotterActivity.java` puts a `Presentation` with a full-screen
//! `SurfaceView` on the first presentation display whenever there is one,
//! and hands its surface here through JNI. The event loop picks the change
//! up and makes a GL surface for it.
//!
//! The Java side runs on Android's UI thread. When a surface is about to go
//! (the display is unplugged), Android requires that nothing draws to it
//! after `surfaceDestroyed` returns, so that call waits until the event loop
//! has dropped its GL surface.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::fs::File;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use blotter_ui::MediaKind;
use jni_sys::{JNI_OK, JNIEnv, JavaVM, jclass, jint, jobject, jstring, jvalue};
use ndk::native_window::NativeWindow;
use winit::dpi::PhysicalSize;
use winit::platform::android::activity::AndroidApp;

use crate::Dialog;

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

/// Called (from Android's UI thread) whenever the output changes or a file
/// was chosen.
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

// File picker
//
// The picker is another activity: Blotter goes to the background while it
// is up (see `suspended` in lib.rs), and Android may even end the process
// meanwhile, to be restarted from the session. So the request and its
// answer are kept here, outside the app state, and the answer is picked up
// when the event loop next looks.

static APP: Mutex<Option<AndroidApp>> = Mutex::new(None);

struct Picking {
    /// What the open picker is choosing for.
    pending: Option<Dialog>,
    /// Its answer, not yet picked up: a path or URI, nothing (cancelled),
    /// or what went wrong.
    answer: Option<(Dialog, Result<Option<PathBuf>, String>)>,
}

static PICKING: Mutex<Picking> = Mutex::new(Picking {
    pending: None,
    answer: None,
});

fn picking() -> std::sync::MutexGuard<'static, Picking> {
    PICKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the app's handle, for calls into the activity.
pub fn set_app(app: AndroidApp) {
    *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(app);
}

/// Shows the system file picker for `dialog`. Media files are copied into
/// the app's storage first; projects stay where they are, as content URIs.
pub fn pick_file(dialog: Dialog, suggested_name: &str) -> Result<(), String> {
    let request = match dialog {
        Dialog::Open => 0,
        Dialog::SaveAs => 1,
        Dialog::Media(_, MediaKind::Image, _) => 2,
        Dialog::Media(_, MediaKind::Video, _) => 3,
    };
    {
        let mut p = picking();
        if p.pending.is_some() {
            return Ok(());
        }
        p.pending = Some(dialog);
    }
    let shown = with_activity(|env, activity| {
        // SAFETY: a valid env and activity, as `with_activity` promises.
        unsafe {
            let name = new_string(env, suggested_name)?;
            let args = [jvalue { i: request }, jvalue { l: name }];
            call(
                env,
                activity,
                c"pickFile",
                c"(ILjava/lang/String;)V",
                &args,
                |f| f.CallVoidMethodA,
            )
            .map(|()| delete_local(env, name))
        }
    });
    if shown.is_none() {
        picking().pending = None;
        return Err("Could not show the file picker".into());
    }
    Ok(())
}

/// The picker's answer, once, after it closes.
pub fn take_file_answer() -> Option<(Dialog, Result<Option<PathBuf>, String>)> {
    picking().answer.take()
}

/// `BlotterActivity.nativeFileChosen(int, String, String)`: the picker
/// closed, with a path (media) or content URI (projects), or nothing.
///
/// # Safety
/// Called by the JVM with valid references.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_io_github_greenjon_blotter_BlotterActivity_nativeFileChosen(
    env: *mut JNIEnv,
    _class: jclass,
    _request: jint,
    path: jstring,
    error: jstring,
) {
    // SAFETY: the JVM passes a valid env and strings (or null).
    let (path, error) = unsafe { (java_string(env, path), java_string(env, error)) };
    let answer = match error {
        Some(e) => Err(e),
        None => Ok(path.map(PathBuf::from)),
    };
    log::info!("picker answered {answer:?}");
    {
        let mut p = picking();
        let Some(dialog) = p.pending.take() else {
            return;
        };
        p.answer = Some((dialog, answer));
    }
    if let Some(wake) = &slot().wake {
        wake();
    }
}

/// The content URI in `path`, if it is one (a project chosen in the picker).
pub fn content_uri(path: &Path) -> Option<&str> {
    path.to_str().filter(|p| p.starts_with("content://"))
}

/// Opens a content URI: `mode` "r" reads, "wt" replaces the contents.
pub fn open_uri(uri: &str, mode: &str) -> std::io::Result<File> {
    let fd = with_activity(|env, activity| {
        // SAFETY: a valid env and activity, as `with_activity` promises.
        unsafe {
            let u = new_string(env, uri)?;
            let m = new_string(env, mode)?;
            let args = [jvalue { l: u }, jvalue { l: m }];
            let fd = call(
                env,
                activity,
                c"openUri",
                c"(Ljava/lang/String;Ljava/lang/String;)I",
                &args,
                |f| f.CallIntMethodA,
            );
            delete_local(env, u);
            delete_local(env, m);
            fd
        }
    });
    match fd {
        // SAFETY: the activity detached the descriptor for us to own.
        Some(fd) if fd >= 0 => Ok(unsafe { File::from_raw_fd(fd) }),
        _ => Err(std::io::Error::other(
            "Android would not open it (moved, deleted, or no longer allowed)",
        )),
    }
}

/// The file name behind a content URI, as the picker showed it.
pub fn uri_name(uri: &str) -> Option<String> {
    static NAMES: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let names = names.get_or_insert_with(HashMap::new);
    if let Some(name) = names.get(uri) {
        return name.clone();
    }
    let name = with_activity(|env, activity| {
        // SAFETY: a valid env and activity, as `with_activity` promises.
        unsafe {
            let u = new_string(env, uri)?;
            let args = [jvalue { l: u }];
            let name = call(
                env,
                activity,
                c"uriName",
                c"(Ljava/lang/String;)Ljava/lang/String;",
                &args,
                |f| f.CallObjectMethodA,
            );
            delete_local(env, u);
            let name = name?;
            let text = java_string(env, name);
            delete_local(env, name);
            text
        }
    });
    names.insert(uri.to_owned(), name.clone());
    name
}

/// Runs `f` with a JNI env for this thread and the activity object.
fn with_activity<R>(f: impl FnOnce(*mut JNIEnv, jobject) -> Option<R>) -> Option<R> {
    let app = APP.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let vm = app.vm_as_ptr().cast::<JavaVM>();
    let activity = app.activity_as_ptr() as jobject;
    let mut env: *mut JNIEnv = std::ptr::null_mut();
    // SAFETY: the VM pointer is valid for the app's life. Attaching a thread
    // that is already attached does nothing; this one stays attached.
    unsafe {
        let attach = (**vm).AttachCurrentThread?;
        let env_out = (&raw mut env).cast::<*mut c_void>();
        if attach(vm, env_out, std::ptr::null_mut()) != JNI_OK || env.is_null() {
            log::error!("cannot attach to the Java VM");
            return None;
        }
    }
    let out = f(env, activity);
    // SAFETY: a valid env.
    unsafe {
        let f = &**env;
        if let (Some(check), Some(describe), Some(clear)) =
            (f.ExceptionCheck, f.ExceptionDescribe, f.ExceptionClear)
            && check(env) != 0
        {
            describe(env);
            clear(env);
            return None;
        }
    }
    out
}

/// Calls `object.name(sig)` with `args`, through the `Call…MethodA`
/// function `pick` chooses. None if the method is missing or threw.
///
/// # Safety
/// `env` and `object` must be valid, and `args` and `pick` must match `sig`.
unsafe fn call<R>(
    env: *mut JNIEnv,
    object: jobject,
    name: &CStr,
    sig: &CStr,
    args: &[jvalue],
    pick: impl FnOnce(
        &jni_sys::JNINativeInterface_,
    ) -> Option<
        unsafe extern "system" fn(*mut JNIEnv, jobject, jni_sys::jmethodID, *const jvalue) -> R,
    >,
) -> Option<R> {
    // SAFETY: as the caller promises.
    unsafe {
        let f = &**env;
        let class = (f.GetObjectClass?)(env, object);
        let method = (f.GetMethodID?)(env, class, name.as_ptr(), sig.as_ptr());
        delete_local(env, class);
        if method.is_null() {
            return None;
        }
        let out = pick(f)?(env, object, method, args.as_ptr());
        ((f.ExceptionCheck?)(env) == 0).then_some(out)
    }
}

/// A new Java string (a local reference).
///
/// # Safety
/// `env` must be valid.
unsafe fn new_string(env: *mut JNIEnv, text: &str) -> Option<jstring> {
    let text = CString::new(text).ok()?;
    // SAFETY: a valid env and a NUL-terminated string.
    let s = unsafe { ((**env).NewStringUTF?)(env, text.as_ptr()) };
    (!s.is_null()).then_some(s)
}

/// # Safety
/// `env` must be valid, and `object` a local reference or null.
unsafe fn delete_local(env: *mut JNIEnv, object: jobject) {
    if !object.is_null() {
        // SAFETY: as the caller promises.
        unsafe {
            if let Some(delete) = (**env).DeleteLocalRef {
                delete(env, object);
            }
        }
    }
}

// Camera permission

/// Whether Blotter may use cameras, as last asked; None to ask again.
static CAMERA_PERMITTED: Mutex<Option<bool>> = Mutex::new(None);

/// Whether Blotter may use cameras. Asks Android only after a change may
/// have happened (the permission prompt, or a visit to the settings).
pub fn camera_permitted() -> bool {
    let mut cached = CAMERA_PERMITTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ok) = *cached {
        return ok;
    }
    let ok = with_activity(|env, activity| {
        // SAFETY: a valid env and activity, as `with_activity` promises.
        unsafe {
            call(env, activity, c"hasCameraPermission", c"()Z", &[], |f| {
                f.CallBooleanMethodA
            })
        }
    })
    .is_some_and(|b| b != 0);
    *cached = Some(ok);
    ok
}

/// Forgets the answer: the user may have changed it in Android's settings.
pub fn forget_camera_permission() {
    *CAMERA_PERMITTED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Shows Android's prompt to allow the camera.
pub fn request_camera_permission() {
    log::info!("asking for the camera permission");
    let shown = with_activity(|env, activity| {
        // SAFETY: a valid env and activity, as `with_activity` promises.
        unsafe {
            call(
                env,
                activity,
                c"requestCameraPermission",
                c"()V",
                &[],
                |f| f.CallVoidMethodA,
            )
        }
    });
    if shown.is_none() {
        log::error!("could not ask for the camera permission");
    }
}

/// `BlotterActivity.nativePermissionsChanged()`: the prompt was answered.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_greenjon_blotter_BlotterActivity_nativePermissionsChanged(
    _env: *mut JNIEnv,
    _class: jclass,
) {
    forget_camera_permission();
    if let Some(wake) = &slot().wake {
        wake();
    }
}
