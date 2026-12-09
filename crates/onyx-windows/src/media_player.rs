//! Native inline audio and video playback engine backed by Windows Media Foundation
//! (`IMFMediaEngine` in Frame-Server mode + WASAPI audio output).

use onyx_core::{OnyxError, OnyxResult, normalize_display_path};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICBitmapLockRead, WICRect,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_AUDIOONLY,
    MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION, MFARGB, MFCreateAttributes,
    MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_core::{BSTR, HRESULT, IUnknown, Interface, implement};

/// Decoded BGRA8 video frame delivered by [`InlineMediaPlayer`].
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Live playback status emitted periodically and on state changes.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaybackStatus {
    pub playing: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub muted: bool,
    pub volume: f64,
    pub ended: bool,
    pub error: Option<String>,
}

/// Update delivered from the Media Foundation playback thread to the UI.
#[derive(Debug, Clone)]
pub enum MediaPlaybackUpdate {
    Frame(VideoFrame),
    Status(MediaPlaybackStatus),
}

#[derive(Debug)]
enum MediaCommand {
    Play,
    Pause,
    Seek(f64),
    SetMuted(bool),
    SetVolume(f64),
    Stop,
}

/// Formats playback seconds as `m:ss` or `h:mm:ss` for media transport controls.
#[must_use]
pub fn format_media_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".to_string();
    }
    let total = seconds.floor() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Scales `(native_w, native_h)` proportionally to fit inside `max_dim`, preserving aspect ratio.
#[must_use]
pub fn scale_video_dimensions(native_w: u32, native_h: u32, max_dim: u32) -> (u32, u32) {
    if native_w == 0 || native_h == 0 || max_dim == 0 {
        return (0, 0);
    }
    let longest = native_w.max(native_h);
    if longest <= max_dim {
        return (native_w, native_h);
    }
    let scale = f64::from(max_dim) / f64::from(longest);
    let w = (f64::from(native_w) * scale).round().max(2.0) as u32;
    let h = (f64::from(native_h) * scale).round().max(2.0) as u32;
    (w, h)
}

/// Handle to a background Media Foundation playback session.
///
/// Dropping this handle signals the worker thread to stop without blocking the caller;
/// call [`Self::stop`] for synchronous teardown.
#[derive(Debug)]
pub struct InlineMediaPlayer {
    tx: mpsc::Sender<MediaCommand>,
    thread: Option<JoinHandle<()>>,
}

impl InlineMediaPlayer {
    /// Starts inline playback for `path` on a dedicated MTA Media Foundation worker thread.
    pub fn start<F>(
        path: PathBuf,
        is_video: bool,
        max_video_dim: u32,
        on_update: F,
    ) -> OnyxResult<Self>
    where
        F: Fn(MediaPlaybackUpdate) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<MediaCommand>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<OnyxResult<()>>(1);
        let thread = std::thread::Builder::new()
            .name("onyx-media-player".to_string())
            .spawn(move || {
                run_media_worker(path, is_video, max_video_dim, rx, ready_tx, on_update);
            })
            .map_err(|err| OnyxError::Platform {
                message: format!("Failed to spawn media playback thread: {err}"),
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err(OnyxError::Platform {
                    message: "Media playback thread terminated during initialization".to_string(),
                })
            }
        }
    }

    pub fn play(&self) {
        let _ = self.tx.send(MediaCommand::Play);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(MediaCommand::Pause);
    }

    pub fn seek(&self, seconds: f64) {
        let _ = self.tx.send(MediaCommand::Seek(seconds));
    }

    pub fn set_muted(&self, muted: bool) {
        let _ = self.tx.send(MediaCommand::SetMuted(muted));
    }

    pub fn set_volume(&self, volume: f64) {
        let _ = self.tx.send(MediaCommand::SetVolume(volume));
    }

    pub fn stop(&mut self) {
        let _ = self.tx.send(MediaCommand::Stop);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InlineMediaPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(MediaCommand::Stop);
        // Detach the worker thread so dropping on the UI thread never blocks synchronously
        // on Media Foundation shutdown; callers wanting synchronous teardown call `stop()`.
        drop(self.thread.take());
    }
}

struct MtaComGuard {
    should_uninit: bool,
    _not_send_sync: PhantomData<*mut ()>,
}

impl MtaComGuard {
    fn init() -> OnyxResult<Self> {
        // SAFETY: `CoInitializeEx` with `COINIT_MULTITHREADED` initializes COM MTA on this worker thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
                _not_send_sync: PhantomData,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
                _not_send_sync: PhantomData,
            })
        } else {
            Err(OnyxError::Platform {
                message: format!("Media Foundation COM init failed (0x{:08X})", hr.0 as u32),
            })
        }
    }
}

impl Drop for MtaComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired strictly with a successful `CoInitializeEx` on this same `!Send` thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct MfStartupGuard {
    started: bool,
}

impl MfStartupGuard {
    fn init() -> OnyxResult<Self> {
        // SAFETY: `MFStartup` initializes Media Foundation once per process/pair with `MFShutdown`.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|err| {
            OnyxError::Platform {
                message: format!("MFStartup failed: {err}"),
            }
        })?;
        Ok(Self { started: true })
    }
}

impl Drop for MfStartupGuard {
    fn drop(&mut self) {
        if self.started {
            // SAFETY: Paired with `MFStartup` above before COM uninitialization.
            let _ = unsafe { MFShutdown() };
        }
    }
}

#[implement(IMFMediaEngineNotify)]
struct MediaEngineNotify {
    ended: Arc<AtomicBool>,
    error_code: Arc<AtomicU32>,
}

impl IMFMediaEngineNotify_Impl for MediaEngineNotify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows_core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32 {
            self.ended.store(true, Ordering::Release);
        } else if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            self.error_code.store(param1 as u32, Ordering::Release);
        }
        Ok(())
    }
}

fn describe_mf_error(code: u32) -> String {
    match code {
        1 => "Playback aborted".to_string(),
        2 => "Media network error".to_string(),
        3 => "Media decode error (unsupported codec)".to_string(),
        4 => "Media format not supported".to_string(),
        _ => format!("Media Foundation playback error ({code})"),
    }
}

struct WicFrameTarget {
    factory: IWICImagingFactory,
    bitmap: Option<IWICBitmap>,
    width: u32,
    height: u32,
}

impl WicFrameTarget {
    fn new() -> OnyxResult<Self> {
        // SAFETY: Creates the standard Windows Imaging Component factory on this initialized COM thread.
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|err| OnyxError::Platform {
                    message: format!("Failed to create WICImagingFactory: {err}"),
                })?;
        Ok(Self {
            factory,
            bitmap: None,
            width: 0,
            height: 0,
        })
    }

    fn ensure_bitmap(&mut self, width: u32, height: u32) -> OnyxResult<&IWICBitmap> {
        if self.bitmap.is_none() || self.width != width || self.height != height {
            // SAFETY: `factory` is a live COM object; pixel format and cache mode are valid constants.
            let bitmap = unsafe {
                self.factory.CreateBitmap(
                    width,
                    height,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapCacheOnLoad,
                )
            }
            .map_err(|err| OnyxError::Platform {
                message: format!("CreateBitmap failed: {err}"),
            })?;
            self.bitmap = Some(bitmap);
            self.width = width;
            self.height = height;
        }
        self.bitmap.as_ref().ok_or_else(|| OnyxError::Platform {
            message: "WIC frame bitmap missing".to_string(),
        })
    }

    fn read_bgra(&self, bitmap: &IWICBitmap) -> Option<VideoFrame> {
        let rc = WICRect {
            X: 0,
            Y: 0,
            Width: self.width as i32,
            Height: self.height as i32,
        };
        // SAFETY: `bitmap` is live and `rc` is strictly within `(0, 0, self.width, self.height)`.
        let lock = unsafe { bitmap.Lock(&rc, WICBitmapLockRead.0 as u32) }.ok()?;
        let mut buf_size = 0u32;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        // SAFETY: `lock` is a valid `IWICBitmapLock`; out pointers are valid stack locations.
        let stride = unsafe {
            let s = lock.GetStride().ok()?;
            lock.GetDataPointer(&mut buf_size, &mut ptr).ok()?;
            s
        };
        if ptr.is_null() {
            return None;
        }
        let row_bytes = (self.width as usize).saturating_mul(4);
        let stride_usize = stride as usize;
        let height_usize = self.height as usize;
        if stride_usize < row_bytes
            || (buf_size as usize) < stride_usize.saturating_mul(height_usize)
        {
            return None;
        }
        // SAFETY: `buf_size >= stride * height` was just verified, so the slice is in bounds for the lock's lifetime.
        let src = unsafe { std::slice::from_raw_parts(ptr, buf_size as usize) };
        let mut bgra = Vec::with_capacity(row_bytes * height_usize);
        for row in 0..height_usize {
            let start = row * stride_usize;
            bgra.extend_from_slice(&src[start..start + row_bytes]);
        }
        Some(VideoFrame {
            width: self.width,
            height: self.height,
            bgra,
        })
    }
}

fn query_status(
    engine: &IMFMediaEngine,
    ended_flag: &AtomicBool,
    error_code: &AtomicU32,
) -> MediaPlaybackStatus {
    // SAFETY: `engine` is a live `IMFMediaEngine` interface on its owning MTA worker thread.
    unsafe {
        let position_secs = {
            let t = engine.GetCurrentTime();
            if t.is_finite() && t >= 0.0 { t } else { 0.0 }
        };
        let duration_secs = {
            let d = engine.GetDuration();
            if d.is_finite() && d >= 0.0 { d } else { 0.0 }
        };
        let is_ended = ended_flag.load(Ordering::Acquire) || engine.IsEnded().as_bool();
        let is_paused = engine.IsPaused().as_bool();
        let muted = engine.GetMuted().as_bool();
        let volume = engine.GetVolume();
        let code = error_code.load(Ordering::Acquire);
        MediaPlaybackStatus {
            playing: !is_paused && !is_ended && code == 0,
            position_secs,
            duration_secs,
            muted,
            volume: if volume.is_finite() {
                volume.clamp(0.0, 1.0)
            } else {
                1.0
            },
            ended: is_ended,
            error: (code != 0).then(|| describe_mf_error(code)),
        }
    }
}

fn run_media_worker<F>(
    path: PathBuf,
    is_video: bool,
    max_video_dim: u32,
    rx: mpsc::Receiver<MediaCommand>,
    ready_tx: mpsc::SyncSender<OnyxResult<()>>,
    on_update: F,
) where
    F: Fn(MediaPlaybackUpdate) + Send + 'static,
{
    let _com = match MtaComGuard::init() {
        Ok(g) => g,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let _mf = match MfStartupGuard::init() {
        Ok(g) => g,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let ended_flag = Arc::new(AtomicBool::new(false));
    let error_code = Arc::new(AtomicU32::new(0));
    let notify: IMFMediaEngineNotify = MediaEngineNotify {
        ended: Arc::clone(&ended_flag),
        error_code: Arc::clone(&error_code),
    }
    .into();

    let engine: IMFMediaEngine = match create_media_engine(&notify, is_video) {
        Ok(eng) => eng,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let mut wic = if is_video {
        match WicFrameTarget::new() {
            Ok(w) => Some(w),
            Err(err) => {
                // SAFETY: Shutdown the engine before dropping COM/MF guards on early failure.
                unsafe {
                    let _ = engine.Shutdown();
                }
                let _ = ready_tx.send(Err(err));
                return;
            }
        }
    } else {
        None
    };

    let source_str = normalize_display_path(&path);
    let source_bstr = BSTR::from(&source_str);
    // SAFETY: `engine` is live and `source_bstr` is a valid BSTR path/URI.
    if let Err(err) = unsafe { engine.SetSource(&source_bstr) } {
        // SAFETY: Shutdown the engine cleanly before returning.
        unsafe {
            let _ = engine.Shutdown();
        }
        let _ = ready_tx.send(Err(OnyxError::Platform {
            message: format!("Failed to load media source: {err}"),
        }));
        return;
    }

    // SAFETY: `engine` has a valid source assigned; `Play` starts playback asynchronously.
    let _ = unsafe { engine.Play() };
    let _ = ready_tx.send(Ok(()));

    let mut last_status_emit = Instant::now() - Duration::from_secs(1);
    let mut last_status: Option<MediaPlaybackStatus> = None;

    loop {
        let currently_playing = {
            let status = query_status(&engine, &ended_flag, &error_code);
            if last_status_emit.elapsed() >= Duration::from_millis(150)
                || last_status.as_ref() != Some(&status)
            {
                last_status = Some(status.clone());
                last_status_emit = Instant::now();
                on_update(MediaPlaybackUpdate::Status(status.clone()));
            }
            status.playing
        };

        if is_video
            && let Some(wic_target) = wic.as_mut()
            && let Some(frame) = try_grab_video_frame(&engine, wic_target, max_video_dim)
        {
            on_update(MediaPlaybackUpdate::Frame(frame));
        }

        let cmd = if currently_playing {
            let timeout = if is_video {
                Duration::from_millis(33)
            } else {
                Duration::from_millis(150)
            };
            match rx.recv_timeout(timeout) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // Sleep with zero CPU wakeups while paused, ended, or errored.
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        if let Some(cmd) = cmd {
            match cmd {
                MediaCommand::Stop => break,
                MediaCommand::Play => {
                    // SAFETY: `engine` is live on this worker thread.
                    unsafe {
                        if ended_flag.swap(false, Ordering::AcqRel) || engine.IsEnded().as_bool() {
                            let _ = engine.SetCurrentTime(0.0);
                        }
                        let _ = engine.Play();
                    }
                    last_status = None;
                }
                MediaCommand::Pause => {
                    // SAFETY: `engine` is live on this worker thread.
                    let _ = unsafe { engine.Pause() };
                    last_status = None;
                }
                MediaCommand::Seek(secs) => {
                    let target = if secs.is_finite() && secs >= 0.0 {
                        secs
                    } else {
                        0.0
                    };
                    ended_flag.store(false, Ordering::Release);
                    // SAFETY: `engine` is live on this worker thread.
                    let _ = unsafe { engine.SetCurrentTime(target) };
                    if is_video
                        && let Some(wic_target) = wic.as_mut()
                        && let Some(frame) =
                            try_grab_video_frame(&engine, wic_target, max_video_dim)
                    {
                        on_update(MediaPlaybackUpdate::Frame(frame));
                    }
                    last_status = None;
                }
                MediaCommand::SetMuted(muted) => {
                    // SAFETY: `engine` is live on this worker thread.
                    let _ = unsafe { engine.SetMuted(muted) };
                    last_status = None;
                }
                MediaCommand::SetVolume(vol) => {
                    let clamped = if vol.is_finite() {
                        vol.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    // SAFETY: `engine` is live on this worker thread.
                    let _ = unsafe { engine.SetVolume(clamped) };
                    last_status = None;
                }
            }
        }
    }

    drop(wic);
    // SAFETY: Shut down `IMFMediaEngine` before releasing COM objects, MF, and COM apartment.
    unsafe {
        let _ = engine.Shutdown();
    }
    drop(engine);
    drop(notify);
}

fn create_media_engine(
    notify: &IMFMediaEngineNotify,
    is_video: bool,
) -> OnyxResult<IMFMediaEngine> {
    let mut attrs = None;
    // SAFETY: `MFCreateAttributes` writes a valid `IMFAttributes` pointer into `attrs`.
    unsafe { MFCreateAttributes(&mut attrs, if is_video { 2 } else { 1 }) }.map_err(|err| {
        OnyxError::Platform {
            message: format!("MFCreateAttributes failed: {err}"),
        }
    })?;
    let attrs = attrs.ok_or_else(|| OnyxError::Platform {
        message: "MFCreateAttributes returned null".to_string(),
    })?;
    let notify_unknown: IUnknown = notify.cast().map_err(|err| OnyxError::Platform {
        message: format!("Failed to cast IMFMediaEngineNotify to IUnknown: {err}"),
    })?;
    // SAFETY: `attrs` and `notify_unknown` are live COM interfaces on this thread.
    unsafe { attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify_unknown) }.map_err(|err| {
        OnyxError::Platform {
            message: format!("Failed to set MediaEngine callback: {err}"),
        }
    })?;
    if is_video {
        // SAFETY: `attrs` is a live COM interface on this thread.
        unsafe {
            attrs.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )
        }
        .map_err(|err| OnyxError::Platform {
            message: format!("Failed to set MediaEngine video format: {err}"),
        })?;
    }

    // SAFETY: `CLSID_MFMediaEngineClassFactory` is a documented in-proc Media Foundation COM class.
    let factory: IMFMediaEngineClassFactory =
        unsafe { CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|err| OnyxError::Platform {
            message: format!("Failed to create MFMediaEngineClassFactory: {err}"),
        })?;

    let flags = if is_video {
        0
    } else {
        MF_MEDIA_ENGINE_AUDIOONLY.0 as u32
    };
    // SAFETY: `factory` and `attrs` are valid COM objects; `CreateInstance` initializes the engine.
    unsafe { factory.CreateInstance(flags, &attrs) }.map_err(|err| OnyxError::Platform {
        message: format!("MFMediaEngineClassFactory::CreateInstance failed: {err}"),
    })
}

#[inline]
fn is_new_video_frame_tick(hr: HRESULT) -> bool {
    hr == S_OK
}

fn try_grab_video_frame(
    engine: &IMFMediaEngine,
    wic: &mut WicFrameTarget,
    max_video_dim: u32,
) -> Option<VideoFrame> {
    let mut pts = 0i64;
    // SAFETY: `engine` is live on its MTA thread. Calling `OnVideoStreamTick` via the COM vtable
    // preserves the raw `HRESULT` so `S_FALSE` (no new frame yet) is distinguished from `S_OK`.
    let hr = unsafe {
        (Interface::vtable(engine).OnVideoStreamTick)(Interface::as_raw(engine), &raw mut pts)
    };
    if !is_new_video_frame_tick(hr) {
        return None;
    }
    let mut native_w = 0u32;
    let mut native_h = 0u32;
    // SAFETY: Output pointers are valid stack integers.
    unsafe {
        engine
            .GetNativeVideoSize(Some(&mut native_w), Some(&mut native_h))
            .ok()?;
    }
    let (w, h) = scale_video_dimensions(native_w, native_h, max_video_dim);
    if w == 0 || h == 0 {
        return None;
    }
    let bitmap = wic.ensure_bitmap(w, h).ok()?.clone();
    let dst_rect = RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    };
    let border = MFARGB {
        rgbBlue: 0,
        rgbGreen: 0,
        rgbRed: 0,
        rgbAlpha: 255,
    };
    // SAFETY: `bitmap` implements `IWICBitmap` in `GUID_WICPixelFormat32bppBGRA`, matching `MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT`.
    unsafe {
        engine
            .TransferVideoFrame(&bitmap, None, &dst_rect, Some(&border))
            .ok()?;
    }
    wic.read_bgra(&bitmap)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    fn write_silent_wav(path: &std::path::Path) {
        let sample_rate: u32 = 8000;
        let num_samples: u32 = 800; // 0.1 s
        let data_bytes: u32 = num_samples * 2;
        let riff_size: u32 = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&1u16.to_le_bytes()); // Mono
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.resize(44 + data_bytes as usize, 0);
        std::fs::write(path, buf).unwrap();
    }

    #[test]
    fn format_media_time_handles_bounds_and_hours() {
        assert_eq!(format_media_time(f64::NAN), "0:00");
        assert_eq!(format_media_time(-5.0), "0:00");
        assert_eq!(format_media_time(0.0), "0:00");
        assert_eq!(format_media_time(9.8), "0:09");
        assert_eq!(format_media_time(75.2), "1:15");
        assert_eq!(format_media_time(3665.0), "1:01:05");
    }

    #[test]
    fn scale_video_dimensions_preserves_aspect_and_caps_longest_side() {
        assert_eq!(scale_video_dimensions(0, 1080, 960), (0, 0));
        assert_eq!(scale_video_dimensions(640, 360, 960), (640, 360));
        assert_eq!(scale_video_dimensions(1920, 1080, 960), (960, 540));
        assert_eq!(scale_video_dimensions(1080, 1920, 960), (540, 960));
    }

    #[test]
    fn inline_media_player_starts_controls_and_drops_cleanly_on_wav() {
        let dir = TempDir::new().unwrap();
        let wav = dir.path().join("silent.wav");
        write_silent_wav(&wav);

        let updates = Arc::new(Mutex::new(Vec::<MediaPlaybackUpdate>::new()));
        let updates_cb = Arc::clone(&updates);
        let mut player = match InlineMediaPlayer::start(wav, false, 0, move |upd| {
            updates_cb.lock().unwrap().push(upd);
        }) {
            Ok(p) => p,
            Err(err) => {
                // Gracefully tolerate headless CI machines with no audio playback endpoint.
                let msg = err.to_string();
                assert!(!msg.is_empty());
                return;
            }
        };

        std::thread::sleep(Duration::from_millis(80));
        player.set_muted(true);
        player.pause();
        player.seek(0.0);
        player.play();
        std::thread::sleep(Duration::from_millis(60));
        player.stop();

        let count = updates.lock().unwrap().len();
        assert!(count > 0, "expected at least one status update from worker");
    }

    #[test]
    fn on_video_stream_tick_requires_exact_s_ok() {
        use windows::Win32::Foundation::E_FAIL;

        assert!(is_new_video_frame_tick(S_OK));
        assert!(!is_new_video_frame_tick(S_FALSE));
        assert!(!is_new_video_frame_tick(E_FAIL));
    }

    #[test]
    fn inline_media_player_drop_without_stop_signals_cleanly() {
        let dir = TempDir::new().unwrap();
        let wav = dir.path().join("silent_drop.wav");
        write_silent_wav(&wav);

        let player = match InlineMediaPlayer::start(wav, false, 0, |_| {}) {
            Ok(p) => p,
            Err(err) => {
                assert!(!err.to_string().is_empty());
                return;
            }
        };

        drop(player);
    }
}
