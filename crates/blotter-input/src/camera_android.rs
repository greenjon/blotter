//! Cameras on Android, through the NDK's camera API: built-in cameras, and
//! USB webcams and capture cards on devices that support them (external
//! cameras, mostly Android 14 and later).
//!
//! One thread lists the cameras every couple of seconds, opens the ones
//! the project shows, and polls each camera's `ImageReader` for the newest
//! frame, converted from YUV like video frames. A camera that disconnects
//! (unplugged, or taken by another app, or Blotter in the background, where
//! Android allows no camera) is opened again when it can be.
//!
//! The camera permission is the app's business: it says whether Blotter
//! may use cameras, and the cameras say why not if it may not.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_int, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ndk::media::image_reader::{AcquireResult, ImageFormat, ImageReader};
use ndk::native_window::NativeWindow;
use ndk_sys as ffi;

use crate::{InputKey, Shared, SourceInfo};

#[link(name = "camera2ndk")]
unsafe extern "C" {}

/// How often the camera list is read, and closed cameras tried again.
const POLL: Duration = Duration::from_secs(2);
/// How often open cameras are looked at for a new frame.
const TICK: Duration = Duration::from_millis(5);
/// The largest picture asked for: enough for projection, light on the CPU.
const MAX_SIZE: (i32, i32) = (1920, 1080);
const YUV_420_888: i32 = 0x23;

enum Message {
    Wanted(BTreeSet<String>, bool),
}

pub(crate) struct Cameras {
    tx: Option<mpsc::Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Cameras {
    pub(crate) fn start(shared: Shared) -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("blotter-cameras".into())
            .spawn(move || run(&shared, &rx));
        let thread = spawned
            .inspect_err(|e| log::error!("could not start the camera thread: {e}"))
            .ok();
        Self {
            tx: Some(tx),
            thread,
        }
    }

    /// Which cameras to stream, and whether Blotter may use cameras at all.
    pub(crate) fn set_wanted(&self, ids: BTreeSet<String>, permitted: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Message::Wanted(ids, permitted));
        }
    }
}

impl Drop for Cameras {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `ACameraManager`, deleted when dropped.
struct Manager(NonNull<ffi::ACameraManager>);

impl Drop for Manager {
    fn drop(&mut self) {
        // SAFETY: owned, deleted once.
        unsafe { ffi::ACameraManager_delete(self.0.as_ptr()) }
    }
}

/// A camera Android offers, and the picture size to ask it for.
struct Camera {
    info: SourceInfo,
    size: (i32, i32),
}

fn run(shared: &Shared, rx: &mpsc::Receiver<Message>) {
    // SAFETY: a plain constructor; the pointer is checked.
    let Some(manager) = NonNull::new(unsafe { ffi::ACameraManager_create() }).map(Manager) else {
        log::error!("no camera manager");
        return;
    };
    let mut wanted = BTreeSet::new();
    let mut permitted = false;
    let mut streams: BTreeMap<String, Stream> = BTreeMap::new();
    let mut last_check: Option<Instant> = None;
    loop {
        let mut changed = false;
        let mut handle = |msg| match msg {
            Message::Wanted(ids, allowed) => {
                (wanted, permitted) = (ids, allowed);
                changed = true;
            }
        };
        match rx.recv_timeout(TICK) {
            Ok(msg) => handle(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(msg) = rx.try_recv() {
            handle(msg);
        }

        if changed {
            streams.retain(|id, _| permitted && wanted.contains(id));
            shared.lock().errors.retain(|key, _| match key {
                InputKey::Camera(id) => wanted.contains(id),
                _ => true,
            });
        }
        if changed || last_check.is_none_or(|t| t.elapsed() >= POLL) {
            last_check = Some(Instant::now());
            let cameras = list(&manager);
            shared.set_camera_sources(cameras.values().map(|c| c.info.clone()).collect());
            for id in &wanted {
                let key = InputKey::Camera(id.clone());
                if !permitted {
                    let why = "Blotter may not use the camera: allow it when asked, or in \
                               Android's settings for Blotter";
                    shared.set_error(&key, Some(why.into()));
                    continue;
                }
                if streams.contains_key(id) {
                    continue;
                }
                let Some(camera) = cameras.get(id) else {
                    shared.set_error(&key, Some(format!("camera {id} is not connected")));
                    continue;
                };
                match Stream::open(&manager, id, camera.size) {
                    Ok(s) => {
                        log::info!(
                            "camera {id} ({}) open at {}×{}",
                            camera.info.description,
                            camera.size.0,
                            camera.size.1
                        );
                        streams.insert(id.clone(), s);
                    }
                    Err(e) => {
                        log::warn!("could not open camera {id}: {e}");
                        shared.set_error(&key, Some(e));
                    }
                }
            }
        }

        streams.retain(|id, stream| {
            let key = InputKey::Camera(id.clone());
            if stream.lost.load(Ordering::Relaxed) {
                log::warn!("camera {id} disconnected");
                shared.set_error(&key, Some("the camera disconnected".into()));
                return false;
            }
            if let Ok(AcquireResult::Image(image)) = stream.reader.acquire_latest_image()
                && let Some(frame) = crate::yuv::to_rgb(&image, stream.size.1 >= 720)
            {
                shared.publish_frame(key, frame);
            }
            true
        });
    }
}

/// The cameras Android offers now, by id.
fn list(manager: &Manager) -> BTreeMap<String, Camera> {
    let mut out = BTreeMap::new();
    let mut ids: *mut ffi::ACameraIdList = null_mut();
    // SAFETY: NDK calls on a valid manager; the list is freed below, and
    // each characteristics object right after use.
    unsafe {
        if ffi::ACameraManager_getCameraIdList(manager.0.as_ptr(), &mut ids).0 != 0 || ids.is_null()
        {
            return out;
        }
        let list = &*ids;
        let count = usize::try_from(list.numCameras).unwrap_or(0);
        let names: Vec<CString> = (0..count)
            .map(|i| CStr::from_ptr(*list.cameraIds.add(i)).to_owned())
            .collect();
        ffi::ACameraManager_deleteCameraIdList(ids);
        let mut facing_count: BTreeMap<u8, usize> = BTreeMap::new();
        for name in names {
            let mut meta: *mut ffi::ACameraMetadata = null_mut();
            if ffi::ACameraManager_getCameraCharacteristics(
                manager.0.as_ptr(),
                name.as_ptr(),
                &mut meta,
            )
            .0 != 0
                || meta.is_null()
            {
                continue;
            }
            let facing = entry(meta, ffi::acamera_metadata_tag::ACAMERA_LENS_FACING.0)
                .and_then(|e| (e.count > 0).then(|| *e.data.u8_))
                .unwrap_or(2);
            let size = stream_size(meta);
            ffi::ACameraMetadata_free(meta);
            let Some(size) = size else { continue };
            let n = facing_count.entry(facing).or_default();
            *n += 1;
            let kind = match facing {
                0 => "Front camera",
                1 => "Back camera",
                _ => "USB camera",
            };
            let id = name.to_string_lossy().into_owned();
            let description = if *n > 1 {
                format!("{kind} {n}")
            } else {
                kind.to_owned()
            };
            out.insert(
                id.clone(),
                Camera {
                    info: SourceInfo {
                        name: id,
                        description,
                    },
                    size,
                },
            );
        }
    }
    out
}

/// A metadata entry, if the camera has it.
///
/// # Safety
/// `meta` must be valid; the entry points into it.
unsafe fn entry(
    meta: *const ffi::ACameraMetadata,
    tag: u32,
) -> Option<ffi::ACameraMetadata_const_entry> {
    let mut e = std::mem::MaybeUninit::uninit();
    // SAFETY: as the caller promises.
    unsafe {
        (ffi::ACameraMetadata_getConstEntry(meta, tag, e.as_mut_ptr()).0 == 0)
            .then(|| e.assume_init())
    }
}

/// The largest YUV output size up to [`MAX_SIZE`], or else the smallest.
///
/// # Safety
/// `meta` must be valid.
unsafe fn stream_size(meta: *const ffi::ACameraMetadata) -> Option<(i32, i32)> {
    let tag = ffi::acamera_metadata_tag::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS.0;
    // SAFETY: as the caller promises; `count` values follow `data`.
    let values = unsafe {
        let e = entry(meta, tag)?;
        std::slice::from_raw_parts(e.data.i32_, e.count as usize)
    };
    // (format, width, height, is input) for each.
    let sizes: Vec<(i32, i32)> = values
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|c| c[0] == YUV_420_888 && c[3] == 0)
        .map(|c| (c[1], c[2]))
        .collect();
    let area = |&(w, h): &(i32, i32)| i64::from(w) * i64::from(h);
    sizes
        .iter()
        .copied()
        .filter(|&(w, h)| w <= MAX_SIZE.0 && h <= MAX_SIZE.1)
        .max_by_key(area)
        .or_else(|| sizes.iter().copied().min_by_key(area))
}

/// An open camera streaming into an `ImageReader`. Dropping it stops the
/// camera and frees everything, in order.
struct Stream {
    session: *mut ffi::ACameraCaptureSession,
    request: *mut ffi::ACaptureRequest,
    target: *mut ffi::ACameraOutputTarget,
    output: *mut ffi::ACaptureSessionOutput,
    container: *mut ffi::ACaptureSessionOutputContainer,
    device: *mut ffi::ACameraDevice,
    // Dropped after the camera is closed (in `drop`), in field order.
    reader: ImageReader,
    _window: NativeWindow,
    _device_callbacks: Box<ffi::ACameraDevice_StateCallbacks>,
    _session_callbacks: Box<ffi::ACameraCaptureSession_stateCallbacks>,
    /// Set by Android's callbacks when the camera goes away.
    lost: Box<AtomicBool>,
    size: (i32, i32),
}

unsafe extern "C" fn on_disconnected(context: *mut c_void, _device: *mut ffi::ACameraDevice) {
    // SAFETY: the context is the stream's `lost` flag, alive while the
    // camera is open.
    unsafe { (*context.cast::<AtomicBool>()).store(true, Ordering::Relaxed) }
}

unsafe extern "C" fn on_error(context: *mut c_void, device: *mut ffi::ACameraDevice, _: c_int) {
    // SAFETY: as above.
    unsafe { on_disconnected(context, device) }
}

impl Stream {
    fn open(manager: &Manager, id: &str, size: (i32, i32)) -> Result<Self, String> {
        let reader = ImageReader::new(size.0, size.1, ImageFormat::YUV_420_888, 3)
            .map_err(|e| format!("cannot make a frame reader: {e:?}"))?;
        let window = reader.window().map_err(|e| format!("{e:?}"))?;
        let lost = Box::new(AtomicBool::new(false));
        let context = (&raw const *lost).cast_mut().cast::<c_void>();
        let device_callbacks = Box::new(ffi::ACameraDevice_StateCallbacks {
            context,
            onDisconnected: Some(on_disconnected),
            onError: Some(on_error),
        });
        let session_callbacks = Box::new(ffi::ACameraCaptureSession_stateCallbacks {
            context,
            onClosed: None,
            onReady: None,
            onActive: None,
        });
        let mut s = Self {
            session: null_mut(),
            request: null_mut(),
            target: null_mut(),
            output: null_mut(),
            container: null_mut(),
            device: null_mut(),
            reader,
            _window: window,
            _device_callbacks: device_callbacks,
            _session_callbacks: session_callbacks,
            lost,
            size,
        };
        let id = CString::new(id).map_err(|e| e.to_string())?;
        let window_ptr = s._window.ptr().as_ptr().cast::<ffi::ACameraWindowType>();
        let check = |status: ffi::camera_status_t, what: &str| {
            if status.0 == 0 {
                Ok(())
            } else {
                Err(format!("could not {what} (camera error {})", status.0))
            }
        };
        // SAFETY: NDK calls in the documented order; every object made is
        // kept in `s`, whose `drop` frees what was made if a step fails.
        unsafe {
            check(
                ffi::ACameraManager_openCamera(
                    manager.0.as_ptr(),
                    id.as_ptr(),
                    &mut *s._device_callbacks,
                    &mut s.device,
                ),
                "open the camera",
            )?;
            check(
                ffi::ACaptureSessionOutputContainer_create(&mut s.container),
                "set up capture",
            )?;
            check(
                ffi::ACaptureSessionOutput_create(window_ptr, &mut s.output),
                "set up capture",
            )?;
            check(
                ffi::ACaptureSessionOutputContainer_add(s.container, s.output),
                "set up capture",
            )?;
            check(
                ffi::ACameraDevice_createCaptureSession(
                    s.device,
                    s.container,
                    &*s._session_callbacks,
                    &mut s.session,
                ),
                "start a capture session",
            )?;
            check(
                ffi::ACameraDevice_createCaptureRequest(
                    s.device,
                    ffi::ACameraDevice_request_template::TEMPLATE_PREVIEW,
                    &mut s.request,
                ),
                "make a capture request",
            )?;
            check(
                ffi::ACameraOutputTarget_create(window_ptr, &mut s.target),
                "set up capture",
            )?;
            check(
                ffi::ACaptureRequest_addTarget(s.request, s.target),
                "set up capture",
            )?;
            let mut requests = [s.request];
            check(
                ffi::ACameraCaptureSession_setRepeatingRequest(
                    s.session,
                    null_mut(),
                    1,
                    requests.as_mut_ptr(),
                    null_mut(),
                ),
                "start the camera",
            )?;
        }
        Ok(s)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: each object is freed once, if it was made, after what
        // uses it.
        unsafe {
            if !self.session.is_null() {
                ffi::ACameraCaptureSession_stopRepeating(self.session);
                ffi::ACameraCaptureSession_close(self.session);
            }
            if !self.request.is_null() {
                ffi::ACaptureRequest_free(self.request);
            }
            if !self.target.is_null() {
                ffi::ACameraOutputTarget_free(self.target);
            }
            if !self.output.is_null() {
                ffi::ACaptureSessionOutput_free(self.output);
            }
            if !self.container.is_null() {
                ffi::ACaptureSessionOutputContainer_free(self.container);
            }
            if !self.device.is_null() {
                ffi::ACameraDevice_close(self.device);
            }
        }
    }
}
