//! PortAudio backend: PortAudio v19.7.0, vendored as the git submodule `third_party/portaudio`
//! and linked statically (see build.rs).
//!
//! `host_api` is PortAudio's host API name (`"Windows WASAPI"`, `"MME"`, `"Core Audio"`,
//! `"ALSA"`, `"JACK Audio Connection Kit"`, ...). A device id is PortAudio's device index as a
//! string, valid for the listing that produced it only: PortAudio enumerates devices at
//! `Pa_Initialize`, so `devices()` re-initializes PortAudio whenever no stream is open (that is
//! how a replugged or newly added card, or a changed default, is seen), and indexes can shift.
//! Call `open_output` right after a fresh `devices()` (aired-output does); `open_output` checks
//! the index against the current list. Only devices with output channels are listed. ALSA's
//! `null` PCM is never listed: it has no clock and would let an output render as fast as the CPU
//! allows.
//!
//! Linux: ALSA is always built in. JACK only with the crate feature `portaudio-jack` (it then
//! links libjack, so the binary needs libjack.so.0 at run time); cpal covers JACK otherwise.
//!
//! Streams are output-only, interleaved `f32`, with `period_frames` frames per callback. A
//! stream whose actual sample rate differs from the requested one by more than 0.01% is closed
//! and refused (PortAudio's ALSA host accepts any rate within 1%, which would play at the wrong
//! speed).
//! `exclusive = true` is only possible on Windows WASAPI (`PaWasapiStreamInfo` with
//! `paWinWasapiExclusive`); on any other host API it is `UnsupportedConfig`.
//!
//! Device loss: PortAudio has no device-lost callback. Every host API calls the stream-finished
//! callback when its audio thread ends; if that happens while the stream is meant to be
//! playing (`stop()` was not called), the stream is reported as `StreamEvent::DeviceLost`.
//! No polling thread is used. A device that is gone but leaves PortAudio's thread running
//! without callbacks is not reported here; aired-output's stall watch catches that case.
//!
//! Every PortAudio call except the two callbacks is made under one process-wide lock
//! (PortAudio's API is not thread-safe). The callbacks never take it.

mod sys;

use crate::{
    Backend, BackendKind, DeviceInfo, EventFn, OutputStream, RenderFn, SoundError, StreamConfig,
    StreamEvent,
};
use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Process-wide PortAudio state. Its mutex (`pa_lock`) is held around every PortAudio call
/// made outside the two callbacks; the callbacks never take it.
struct PaState {
    /// Live `Holder`s: one per backend and one per open stream.
    holders: usize,
    /// Open `PaOutput` streams. PortAudio is never terminated while this is above zero.
    open_streams: usize,
    /// Whether this process holds PortAudio's (single) initialization.
    initialised: bool,
    /// True from a backend's own initialization (`Holder::acquire`) until the next
    /// `devices()`: PortAudio's device list is as fresh as it can be, so that one listing need
    /// not initialize again. Never set by the (re-)initialization inside `devices()`, so every
    /// later listing re-reads the devices.
    fresh: bool,
    /// How many times `devices()` has (re-)initialized PortAudio.
    reinits: u64,
}

static PA: Mutex<PaState> = Mutex::new(PaState {
    holders: 0,
    open_streams: 0,
    initialised: false,
    fresh: false,
    reinits: 0,
});

fn pa_lock() -> MutexGuard<'static, PaState> {
    PA.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `devices()` does before listing.
#[derive(Debug, PartialEq, Eq)]
enum Enumerate {
    /// A stream is open, or this is the first listing since a backend's own initialization
    /// (`fresh`): list what PortAudio already knows.
    Keep,
    /// Not initialized (a re-initialization failed earlier): initialize.
    Init,
    /// No stream open: terminate and initialize, so PortAudio enumerates the devices afresh.
    Reinit,
}

fn enumerate_plan(open_streams: usize, initialised: bool, fresh: bool) -> Enumerate {
    match (initialised, open_streams, fresh) {
        (false, _, _) => Enumerate::Init,
        (true, 0, false) => Enumerate::Reinit,
        (true, _, _) => Enumerate::Keep,
    }
}

/// Initializes PortAudio if this process has not. Call under the lock.
fn ensure_initialised(st: &mut PaState) -> Result<(), SoundError> {
    if st.initialised {
        return Ok(());
    }
    // SAFETY: serialised by the lock. The process holds at most one initialization
    // (`initialised`), paired with one Pa_Terminate; a failed Pa_Initialize is not counted by
    // PortAudio, so nothing is owed then.
    let err = unsafe { sys::Pa_Initialize() };
    if err != sys::paNoError {
        return Err(SoundError::Backend(format!("Pa_Initialize: {}", error_text(err))));
    }
    st.initialised = true;
    Ok(())
}

/// Terminates PortAudio if initialized and no stream is open. Call under the lock.
///
/// On Linux, PortAudio's ALSA host calls `snd_config_update_free_global` here, which frees
/// alsa-lib's process-wide configuration. cpal's ALSA host must not be listing or opening a
/// device in this process at that moment. aired-output uses one backend at a time, but cpal's
/// device listing runs on a helper thread that is abandoned (left running) when it times out
/// (`cpal_backend::list_host_guarded`), so a process that uses both backends, such as an output
/// with `--backend-fallback`, could in principle overlap the two.
fn terminate_if_idle(st: &mut PaState) {
    if st.initialised && st.open_streams == 0 {
        // SAFETY: serialised by the lock; pairs this process's one Pa_Initialize, and no stream
        // is open, so none is closed under its owner.
        unsafe { sys::Pa_Terminate() };
        st.initialised = false;
    }
}

/// Keeps PortAudio usable while it lives: held by every backend and every open stream. When the
/// last one goes, PortAudio is terminated.
struct Holder;

impl Holder {
    /// A new holder; initializes PortAudio if needed. Call under the lock.
    fn acquire(st: &mut PaState) -> Result<Holder, SoundError> {
        let was = st.initialised;
        ensure_initialised(st)?;
        if !was {
            // Only this initialization lets the next listing skip the re-read: the one a
            // backend pays for when it is created.
            st.fresh = true;
        }
        st.holders += 1;
        Ok(Holder)
    }

    /// Another holder while PortAudio is known to be initialized (a stream was just opened):
    /// cannot fail. Call under the lock.
    fn another(st: &mut PaState) -> Holder {
        debug_assert!(st.initialised, "Holder::another with PortAudio not initialized");
        st.holders += 1;
        Holder
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let mut st = pa_lock();
        st.holders -= 1;
        if st.holders == 0 {
            terminate_if_idle(&mut st);
        }
    }
}

/// How many times `devices()` has (re-)initialized PortAudio (for tests).
#[cfg(test)]
pub(crate) fn reinit_count() -> u64 {
    pa_lock().reinits
}

/// A C string from PortAudio, or "" for null.
fn c_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: PortAudio's strings (error texts, names) are NUL-terminated and stay valid while
    // PortAudio is initialized; this copies it at once.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// PortAudio's text for an error code, plus the host API's own error for host errors.
fn error_text(err: sys::PaError) -> String {
    // SAFETY: Pa_GetErrorText accepts any code and returns a static string.
    let text = c_string(unsafe { sys::Pa_GetErrorText(err) });
    if err == sys::paUnanticipatedHostError {
        // SAFETY: returns a pointer to PortAudio's one process-global record (or null). Any
        // thread, audio threads included, may overwrite it, so it is used for diagnostic text
        // only; the text pointer it holds is a static string or PortAudio-owned buffer that
        // stays allocated while PortAudio is initialized, and it is copied at once.
        let info = unsafe { sys::Pa_GetLastHostErrorInfo() };
        if !info.is_null() {
            // SAFETY: non-null pointer to that static record.
            let info = unsafe { &*info };
            let host = c_string(info.errorText);
            return format!("{text}: {host} (host error {})", info.errorCode);
        }
    }
    format!("{text} ({err})")
}

/// Devices never offered.
fn hidden_device(host_api: &str, name: &str) -> bool {
    host_api == "ALSA" && name == "null"
}

/// The `SoundError` for a refused configuration or a failed open. Refused rates and channel
/// counts always say "unsupported": aired-output reports them as such.
fn open_error(device_id: &str, err: sys::PaError, text: &str, cfg: &StreamConfig) -> SoundError {
    let unsupported =
        |what: String| SoundError::UnsupportedConfig(format!("{device_id}: {what} ({text})"));
    match err {
        sys::paInvalidSampleRate => {
            unsupported(format!("sample rate {} Hz is unsupported", cfg.sample_rate))
        }
        sys::paInvalidChannelCount => {
            unsupported(format!("{} output channels is unsupported", cfg.channels))
        }
        sys::paSampleFormatNotSupported => unsupported("f32 output is unsupported".into()),
        sys::paBufferTooBig | sys::paBufferTooSmall => {
            unsupported(format!("a period of {} frames is unsupported", cfg.period_frames))
        }
        sys::paIncompatibleHostApiSpecificStreamInfo | sys::paInvalidFlag => {
            unsupported("this stream mode is unsupported".into())
        }
        sys::paInvalidDevice => SoundError::NoSuchDevice(device_id.to_string()),
        _ => SoundError::Backend(format!("{device_id}: {text}")),
    }
}

/// What this backend needs to know about one PortAudio device.
struct Dev {
    index: sys::PaDeviceIndex,
    name: String,
    host_api: String,
    host_type: sys::PaHostApiTypeId,
    max_output_channels: u16,
    default_sample_rate: f64,
    low_latency: f64,
}

/// The device at `index`, if it exists, has outputs and is not hidden. Call under the lock.
fn device(index: sys::PaDeviceIndex) -> Option<Dev> {
    // SAFETY: under the lock while initialized; any index is accepted (null if out of range).
    let info = unsafe { sys::Pa_GetDeviceInfo(index) };
    if info.is_null() {
        return None;
    }
    // SAFETY: non-null; PortAudio keeps it valid until Pa_Terminate, and it is copied here.
    let info = unsafe { &*info };
    if info.maxOutputChannels <= 0 {
        return None;
    }
    // SAFETY: as above, for the device's own host API index.
    let host = unsafe { sys::Pa_GetHostApiInfo(info.hostApi) };
    if host.is_null() {
        return None;
    }
    // SAFETY: non-null; valid until Pa_Terminate, copied here.
    let host = unsafe { &*host };
    let dev = Dev {
        index,
        name: c_string(info.name),
        host_api: c_string(host.name),
        host_type: host.type_,
        max_output_channels: u16::try_from(info.maxOutputChannels).unwrap_or(u16::MAX),
        default_sample_rate: info.defaultSampleRate,
        low_latency: info.defaultLowOutputLatency,
    };
    if hidden_device(&dev.host_api, &dev.name) { None } else { Some(dev) }
}

fn params(
    dev: &Dev,
    channels: u16,
    latency: f64,
    host_specific: *mut c_void,
) -> sys::PaStreamParameters {
    sys::PaStreamParameters {
        device: dev.index,
        channelCount: c_int::from(channels),
        sampleFormat: sys::paFloat32,
        suggestedLatency: latency,
        hostApiSpecificStreamInfo: host_specific,
    }
}

/// `Ok` if PortAudio says it can open this output format. Call under the lock.
fn format_supported(p: &sys::PaStreamParameters, rate: f64) -> Result<(), sys::PaError> {
    // SAFETY: under the lock while initialized; `p` is a valid output description whose host
    // specific pointer (if any) outlives this call. No input parameters.
    let err = unsafe { sys::Pa_IsFormatSupported(ptr::null(), p, rate) };
    if err == sys::paFormatIsSupported as sys::PaError { Ok(()) } else { Err(err) }
}

/// Call under the lock.
fn describe(dev: &Dev) -> DeviceInfo {
    let p = params(dev, 2.min(dev.max_output_channels), dev.low_latency, ptr::null_mut());
    DeviceInfo {
        backend: BackendKind::PortAudio,
        host_api: dev.host_api.clone(),
        name: dev.name.clone(),
        id: dev.index.to_string(),
        max_output_channels: dev.max_output_channels,
        default_sample_rate: dev.default_sample_rate.round() as u32,
        supports_44k1: format_supported(&p, 44_100.0).is_ok(),
        supports_48k: format_supported(&p, 48_000.0).is_ok(),
    }
}

/// The default output device's id on the default host API, if PortAudio has one.
#[cfg(test)]
pub(crate) fn default_output_id() -> Option<String> {
    let _g = pa_lock();
    // SAFETY: under the lock; callers hold an initialized backend.
    let index = unsafe { sys::Pa_GetDefaultOutputDevice() };
    (index != sys::paNoDevice).then(|| index.to_string())
}

/// The default output device's id on the host API named `host_api`, if any.
#[cfg(test)]
pub(crate) fn default_output_id_on(host_api: &str) -> Option<String> {
    let _g = pa_lock();
    // SAFETY: under the lock; callers hold an initialized backend.
    let count = unsafe { sys::Pa_GetHostApiCount() };
    (0..count).find_map(|i| {
        // SAFETY: under the lock; i is a valid host API index; the record is copied at once.
        let info = unsafe { sys::Pa_GetHostApiInfo(i).as_ref() }?;
        let ok = c_string(info.name) == host_api && info.defaultOutputDevice != sys::paNoDevice;
        ok.then(|| info.defaultOutputDevice.to_string())
    })
}

/// WASAPI exclusive mode.
// Written for Windows but never compiled or run there yet (built and tested on Linux only).
#[cfg(windows)]
fn wasapi_exclusive() -> sys::PaWasapiStreamInfo {
    // SAFETY: a plain C struct of integers, enums, and nullable function pointers (Option), for
    // all of which zero is valid; it means "no optional fields".
    let mut info: sys::PaWasapiStreamInfo = unsafe { std::mem::zeroed() };
    info.size = std::mem::size_of::<sys::PaWasapiStreamInfo>() as c_ulong;
    info.hostApiType = sys::paWASAPI;
    info.version = 1;
    info.flags = sys::paWinWasapiExclusive as c_ulong;
    info
}

/// True if a stream really running at `actual` Hz plays `requested` Hz at the right speed:
/// within 0.01% (1 frame in 10 000; a 48 kHz stream off by more drifts over 8.6 s a day).
fn rate_matches(requested: f64, actual: f64) -> bool {
    requested > 0.0 && actual.is_finite() && (actual - requested).abs() <= requested * 1e-4
}

/// Closes a stream that was opened but never started, then frees its callback state. Call
/// under the lock.
///
/// # Safety
/// `stream` and `state` come from a successful `Pa_OpenStream` (with `state` as its user data)
/// and the stream was never started; neither is used afterwards.
unsafe fn close_unstarted(stream: *mut sys::PaStream, state: *mut CallbackState) {
    // SAFETY: per the contract: a stopped stream runs no callbacks, and after Pa_CloseStream
    // PortAudio has forgotten `state`, which came from Box::into_raw.
    unsafe {
        if sys::Pa_CloseStream(stream) == sys::paNoError {
            drop(Box::from_raw(state));
        }
        // If the close failed `state` is leaked rather than freed under PortAudio.
    }
}

pub(crate) struct PortAudioBackend {
    _holder: Holder,
}

impl PortAudioBackend {
    pub(crate) fn new() -> Result<Self, SoundError> {
        Ok(Self { _holder: Holder::acquire(&mut pa_lock())? })
    }

    /// `open_output` without the box.
    fn open(
        &self,
        device_id: &str,
        cfg: &StreamConfig,
        render: RenderFn,
        events: EventFn,
        xruns: Arc<AtomicU64>,
    ) -> Result<PaOutput, SoundError> {
        if cfg.channels == 0 || cfg.period_frames == 0 || cfg.sample_rate == 0 {
            return Err(SoundError::UnsupportedConfig(
                "zero sample rate, channels or period is unsupported".into(),
            ));
        }
        let no_such = || SoundError::NoSuchDevice(device_id.to_string());
        let index: sys::PaDeviceIndex = device_id.parse().map_err(|_| no_such())?;
        let rate = f64::from(cfg.sample_rate);

        let mut st = pa_lock();
        if !st.initialised {
            return Err(SoundError::Backend(
                "PortAudio is not initialized (re-initializing it failed); the next device \
                 listing retries"
                    .into(),
            ));
        }
        // Checks the index against the current device list.
        let dev = device(index).ok_or_else(no_such)?;
        if cfg.exclusive && dev.host_type != sys::paWASAPI {
            return Err(SoundError::UnsupportedConfig(format!(
                "{device_id}: exclusive mode is unsupported on host API {:?} \
                 (only on Windows WASAPI)",
                dev.host_api
            )));
        }
        if cfg.channels > dev.max_output_channels {
            return Err(SoundError::UnsupportedConfig(format!(
                "{device_id}: {} output channels is unsupported ({} has {})",
                cfg.channels, dev.name, dev.max_output_channels
            )));
        }
        #[cfg(windows)]
        let mut wasapi = wasapi_exclusive();
        #[cfg(windows)]
        let host_specific: *mut c_void =
            if cfg.exclusive { (&raw mut wasapi).cast() } else { ptr::null_mut() };
        #[cfg(not(windows))]
        let host_specific: *mut c_void = ptr::null_mut();
        // At least two periods of buffering, so one late callback is not an underrun.
        let latency = dev.low_latency.max(2.0 * f64::from(cfg.period_frames) / rate);
        let p = params(&dev, cfg.channels, latency, host_specific);
        if let Err(err) = format_supported(&p, rate) {
            return Err(open_error(device_id, err, &error_text(err), cfg));
        }

        let state = Box::into_raw(Box::new(CallbackState {
            render: UnsafeCell::new(render),
            events: UnsafeCell::new(events),
            xruns,
            channels: usize::from(cfg.channels),
            stopping: AtomicBool::new(true),
            poisoned: AtomicBool::new(false),
        }));
        let mut stream: *mut sys::PaStream = ptr::null_mut();
        // SAFETY: under the lock while initialized. `p` (and the WASAPI info it may point to)
        // lives through the call; PortAudio copies it. `state` is a live heap pointer that stays
        // valid until after Pa_CloseStream (see PaOutput::stop and close_unstarted).
        let err = unsafe {
            sys::Pa_OpenStream(
                &mut stream,
                ptr::null(),
                &p,
                rate,
                c_ulong::from(cfg.period_frames),
                sys::paNoFlag,
                Some(data_callback),
                state.cast(),
            )
        };
        if err != sys::paNoError {
            // SAFETY: the open failed, so PortAudio holds no copy of `state`; it is ours.
            drop(unsafe { Box::from_raw(state) });
            return Err(open_error(device_id, err, &error_text(err), cfg));
        }
        // PortAudio's ALSA host accepts any rate within 1% of the request.
        // SAFETY: under the lock; `stream` is open; the record is copied at once.
        let actual = unsafe { sys::Pa_GetStreamInfo(stream).as_ref() }.map(|i| i.sampleRate);
        if !actual.is_some_and(|a| rate_matches(rate, a)) {
            // SAFETY: just opened with `state` as user data, never started, not used again.
            unsafe { close_unstarted(stream, state) };
            let runs = actual.map_or("an unknown rate".into(), |a| format!("{a} Hz"));
            return Err(SoundError::UnsupportedConfig(format!(
                "{device_id}: sample rate {} Hz is unsupported (device runs at {runs})",
                cfg.sample_rate
            )));
        }
        // SAFETY: under the lock; `stream` was just opened and is stopped, as required.
        let err = unsafe { sys::Pa_SetStreamFinishedCallback(stream, Some(finished_callback)) };
        if err != sys::paNoError {
            let text = error_text(err);
            // SAFETY: just opened with `state` as user data, never started, not used again.
            unsafe { close_unstarted(stream, state) };
            return Err(SoundError::Backend(format!("{device_id}: {text}")));
        }
        // The holder first, so the stream is never counted open without one.
        let holder = Holder::another(&mut st);
        st.open_streams += 1;
        drop(st);
        Ok(PaOutput { stream, state, _holder: holder })
    }
}

impl Backend for PortAudioBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::PortAudio
    }

    /// Re-initializes PortAudio first when no stream of this process is open, so cards added,
    /// removed or replugged since the last listing (and a changed default) are seen; device ids
    /// from an earlier listing may then mean other devices. The first listing after PortAudio
    /// was initialized (a new backend) uses that initialization's list instead of paying for a
    /// second one. Rates are probed by opening each device (ALSA opens the PCM), so call this
    /// only when no stream is open: a busy device reads as supporting neither rate.
    fn devices(&self) -> Result<Vec<DeviceInfo>, SoundError> {
        let mut st = pa_lock();
        let plan = enumerate_plan(st.open_streams, st.initialised, st.fresh);
        st.fresh = false;
        match plan {
            Enumerate::Keep => {}
            Enumerate::Init => {
                ensure_initialised(&mut st)?;
                st.reinits += 1;
            }
            Enumerate::Reinit => {
                terminate_if_idle(&mut st);
                // On failure `initialised` stays false: open_output refuses with Backend, and
                // the next devices() tries again.
                ensure_initialised(&mut st)?;
                st.reinits += 1;
            }
        }
        // SAFETY: under the lock; initialized (checked above).
        let count = unsafe { sys::Pa_GetDeviceCount() };
        if count < 0 {
            return Err(SoundError::Backend(format!("Pa_GetDeviceCount: {}", error_text(count))));
        }
        Ok((0..count).filter_map(device).map(|d| describe(&d)).collect())
    }

    fn open_output(
        &self,
        device_id: &str,
        cfg: &StreamConfig,
        render: RenderFn,
        events: EventFn,
        xruns: Arc<AtomicU64>,
    ) -> Result<Box<dyn OutputStream>, SoundError> {
        Ok(Box::new(self.open(device_id, cfg, render, events, xruns)?))
    }
}

/// Shared with PortAudio's threads through the stream's user-data pointer.
struct CallbackState {
    /// Only the data callback touches this.
    render: UnsafeCell<RenderFn>,
    /// Only the stream-finished callback touches this.
    events: UnsafeCell<EventFn>,
    xruns: Arc<AtomicU64>,
    channels: usize,
    /// True except between `start()` and `stop()`: a stream that finishes while this is false
    /// was stopped by PortAudio, not by us.
    stopping: AtomicBool,
    /// Set if `render` panicked; from then on the stream plays silence.
    poisoned: AtomicBool,
}

/// PortAudio's data callback; runs on its audio thread. No allocation, locks or I/O (a
/// panic's unwinding is the only exception), and never unwinds into C.
unsafe extern "C" fn data_callback(
    _input: *const c_void,
    output: *mut c_void,
    frames: c_ulong,
    _time: *const sys::PaStreamCallbackTimeInfo,
    flags: sys::PaStreamCallbackFlags,
    user: *mut c_void,
) -> c_int {
    // SAFETY: `user` is the CallbackState given to Pa_OpenStream; it is freed only after
    // Pa_CloseStream returns, after which PortAudio makes no more callbacks.
    let state = unsafe { &*user.cast::<CallbackState>() };
    if flags & sys::paOutputUnderflow != 0 {
        state.xruns.fetch_add(1, Ordering::Relaxed);
    }
    if !output.is_null() {
        let len = (frames as usize).saturating_mul(state.channels);
        // SAFETY: an output-only, interleaved paFloat32 stream: PortAudio hands us a buffer of
        // `frames * channels` f32 that is ours for the duration of this call.
        let buf = unsafe { std::slice::from_raw_parts_mut(output.cast::<f32>(), len) };
        buf.fill(0.0);
        if !state.poisoned.load(Ordering::Relaxed) {
            // SAFETY: only this callback touches `render`, and PortAudio never runs two data
            // callbacks of one stream at once.
            let render = unsafe { &mut *state.render.get() };
            if catch_unwind(AssertUnwindSafe(|| render(buf))).is_err() {
                state.poisoned.store(true, Ordering::Relaxed);
                buf.fill(0.0);
            }
        }
    }
    sys::paContinue as c_int
}

/// Called by PortAudio when the stream's audio thread ends, whoever stopped it.
unsafe extern "C" fn finished_callback(user: *mut c_void) {
    // SAFETY: as in `data_callback`; Pa_CloseStream waits for this callback to return.
    let state = unsafe { &*user.cast::<CallbackState>() };
    if state.stopping.load(Ordering::SeqCst) {
        return;
    }
    // SAFETY: only this callback touches `events`, and PortAudio calls it once per stop.
    let events = unsafe { &mut *state.events.get() };
    let lost = "PortAudio stopped the stream by itself (device lost or host error)";
    let _ = catch_unwind(AssertUnwindSafe(|| events(StreamEvent::DeviceLost(lost.into()))));
}

struct PaOutput {
    /// Null once closed.
    stream: *mut sys::PaStream,
    /// Freed (and nulled) only after Pa_CloseStream has returned.
    state: *mut CallbackState,
    /// Dropped after `Drop::drop` has closed the stream, so PortAudio is terminated last.
    _holder: Holder,
}

impl PaOutput {
    fn state(&self) -> Option<&CallbackState> {
        // SAFETY: `state` is null or a live CallbackState owned by this stream.
        unsafe { self.state.as_ref() }
    }

    /// The rate the stream really runs at, as PortAudio reports it.
    #[cfg(test)]
    fn actual_rate(&self) -> Option<f64> {
        self.state()?;
        let _g = pa_lock();
        // SAFETY: under the lock; `stream` is open. The record is copied at once.
        unsafe { sys::Pa_GetStreamInfo(self.stream).as_ref() }.map(|i| i.sampleRate)
    }
}

impl OutputStream for PaOutput {
    fn start(&mut self) -> Result<(), SoundError> {
        let Some(state) = self.state() else {
            return Err(SoundError::Backend("stream already stopped".into()));
        };
        // `was_stopping` is false if the stream is already running: a failed second start must
        // not switch loss detection off.
        let was_stopping = state.stopping.swap(false, Ordering::SeqCst);
        let _g = pa_lock();
        // SAFETY: under the lock; `stream` is open (state is non-null only while it is).
        let err = unsafe { sys::Pa_StartStream(self.stream) };
        if err != sys::paNoError {
            if was_stopping {
                state.stopping.store(true, Ordering::SeqCst);
            }
            return Err(SoundError::Backend(format!("Pa_StartStream: {}", error_text(err))));
        }
        Ok(())
    }

    /// Aborts (does not drain) and closes the stream; the stream cannot be started again.
    fn stop(&mut self) {
        let Some(state) = self.state() else { return };
        state.stopping.store(true, Ordering::SeqCst);
        let mut st = pa_lock();
        // SAFETY: under the lock; `stream` is open. Pa_AbortStream (an error if already
        // stopped, which is fine) and Pa_CloseStream return only once PortAudio's callbacks for
        // this stream have finished; only then is `state` freed.
        let closed = unsafe {
            sys::Pa_AbortStream(self.stream);
            sys::Pa_CloseStream(self.stream)
        };
        if closed == sys::paNoError {
            // SAFETY: from Box::into_raw in `open`; PortAudio has forgotten it.
            drop(unsafe { Box::from_raw(self.state) });
            st.open_streams -= 1;
        } else {
            eprintln!(
                "aired-sound: PortAudio could not close a stream ({}); it stays counted as open, \
                 so PortAudio is no longer re-initialized: devices added or replugged from now on \
                 are not seen until this process restarts",
                error_text(closed)
            );
        }
        // If the close failed we cannot know that no callback still runs, so `state` is
        // leaked rather than freed under it, and the stream stays counted as open: PortAudio
        // is then never terminated (nor re-enumerated) under it.
        self.state = ptr::null_mut();
        self.stream = ptr::null_mut();
    }

    /// PortAudio's own estimate of the output latency (buffering in PortAudio and the host
    /// API; the hardware may add more).
    fn latency_ms(&self) -> Option<f64> {
        self.state()?;
        let _g = pa_lock();
        // SAFETY: under the lock; `stream` is open. The record is copied at once.
        let info = unsafe { sys::Pa_GetStreamInfo(self.stream).as_ref() }?;
        Some(info.outputLatency * 1000.0)
    }
}

impl Drop for PaOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Tests that need a sound device are `#[ignore]`d; run them with `-- --ignored`.
#[cfg(test)]
mod tests {
    use super::{default_output_id, default_output_id_on};
    use crate::*;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// PortAudio's state is process-wide and these tests count re-initializations and open
    /// streams, so the tests that touch PortAudio run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pa() -> Box<dyn Backend> {
        backend(BackendKind::PortAudio, NullOptions::default()).expect("PortAudio backend")
    }

    /// Host APIs PortAudio must offer on this OS.
    fn expected_host_apis() -> &'static [&'static str] {
        if cfg!(windows) {
            &["MME", "Windows WASAPI"]
        } else if cfg!(target_os = "macos") {
            &["Core Audio"]
        } else {
            &["ALSA"]
        }
    }

    fn cfg(sample_rate: u32, channels: u16, exclusive: bool) -> StreamConfig {
        StreamConfig { sample_rate, channels, period_frames: 480, exclusive }
    }

    fn try_open(b: &dyn Backend, id: &str, cfg: &StreamConfig) -> Result<(), SoundError> {
        let xruns = Arc::new(AtomicU64::new(0));
        b.open_output(id, cfg, Box::new(|_| {}), Box::new(|_| {}), xruns).map(|_| ())
    }

    #[test]
    fn alsa_null_pcm_is_hidden() {
        assert!(super::hidden_device("ALSA", "null"));
        assert!(!super::hidden_device("ALSA", "default"));
        assert!(!super::hidden_device("ALSA", "pulse"));
        assert!(!super::hidden_device("JACK Audio Connection Kit", "null"));
        assert!(!super::hidden_device("Windows WASAPI", "null"));
    }

    #[test]
    fn enumerates_afresh_only_with_no_stream_open() {
        use super::{Enumerate, enumerate_plan};
        assert_eq!(enumerate_plan(0, true, false), Enumerate::Reinit);
        assert_eq!(enumerate_plan(1, true, false), Enumerate::Keep);
        assert_eq!(enumerate_plan(3, true, false), Enumerate::Keep);
        assert_eq!(enumerate_plan(0, false, false), Enumerate::Init);
        assert_eq!(enumerate_plan(0, false, true), Enumerate::Init);
        // Just initialized (a new backend): its list is fresh, no second initialization.
        assert_eq!(enumerate_plan(0, true, true), Enumerate::Keep);
    }

    /// Needs no device: a new backend's first listing does not initialize PortAudio again;
    /// every later one (no stream open) does, the third as well as the second (the
    /// re-initialization inside a listing must not let the next listing skip its re-read).
    #[test]
    fn first_listing_after_init_does_not_reinitialize() {
        let _serial = serial();
        let b = pa();
        let n0 = super::reinit_count();
        b.devices().unwrap();
        assert_eq!(super::reinit_count(), n0, "the first listing re-initialized");
        for k in 1..=4u64 {
            b.devices().unwrap();
            assert_eq!(super::reinit_count(), n0 + k, "listing {} did not re-enumerate", k + 1);
        }
    }

    #[test]
    fn rate_must_match_within_a_hundredth_of_a_percent() {
        use super::rate_matches;
        assert!(rate_matches(48_000.0, 48_000.0));
        assert!(rate_matches(48_000.0, 48_004.0));
        assert!(rate_matches(48_000.0, 47_996.0));
        assert!(!rate_matches(48_000.0, 48_005.0));
        assert!(!rate_matches(48_000.0, 48_480.0)); // ALSA's 1% tolerance
        assert!(!rate_matches(48_000.0, 44_100.0));
        assert!(!rate_matches(48_000.0, f64::NAN));
        assert!(!rate_matches(48_000.0, f64::INFINITY));
        assert!(!rate_matches(48_000.0, 0.0));
        assert!(!rate_matches(0.0, 0.0));
    }

    #[test]
    fn refused_formats_say_unsupported() {
        let c = cfg(44_100, 6, false);
        for err in [
            super::sys::paInvalidSampleRate,
            super::sys::paInvalidChannelCount,
            super::sys::paSampleFormatNotSupported,
            super::sys::paBufferTooBig,
            super::sys::paIncompatibleHostApiSpecificStreamInfo,
        ] {
            match super::open_error("3", err, "text", &c) {
                SoundError::UnsupportedConfig(m) => assert!(m.contains("unsupported"), "{m}"),
                e => panic!("{err}: {e:?}"),
            }
        }
        let rate = super::open_error("3", super::sys::paInvalidSampleRate, "Invalid", &c);
        assert!(rate.to_string().contains("44100 Hz is unsupported"), "{rate}");
        let ch = super::open_error("3", super::sys::paInvalidChannelCount, "Invalid", &c);
        assert!(ch.to_string().contains("6 output channels is unsupported"), "{ch}");
        let dev = super::open_error("3", super::sys::paInvalidDevice, "Invalid", &c);
        assert_eq!(dev, SoundError::NoSuchDevice("3".into()));
        let busy = super::open_error("3", super::sys::paDeviceUnavailable, "busy", &c);
        assert!(matches!(busy, SoundError::Backend(_)), "{busy:?}");
    }

    /// Needs no device: PortAudio initializes with none. Backends share the process's one
    /// Pa_Initialize through holders; dropping one must not shut PortAudio down under the other,
    /// and dropping the last terminates it so the next backend initializes afresh.
    #[test]
    fn backends_initialize_and_terminate_in_pairs() {
        let _serial = serial();
        let a = pa();
        let b = pa();
        let listed = a.devices().unwrap().len();
        drop(a);
        assert_eq!(b.devices().unwrap().len(), listed);
        drop(b);
        let c = pa();
        assert_eq!(c.devices().unwrap().len(), listed);
    }

    #[test]
    fn bad_ids_and_zero_configs_are_refused() {
        let _serial = serial();
        let b = pa();
        for id in ["", "x", "-1", "99999", "1.5"] {
            let r = try_open(b.as_ref(), id, &cfg(48_000, 2, false));
            assert!(matches!(r, Err(SoundError::NoSuchDevice(_))), "{id}: {r:?}");
        }
        for c in [cfg(0, 2, false), cfg(48_000, 0, false)] {
            let r = try_open(b.as_ref(), "0", &c);
            assert!(matches!(r, Err(SoundError::UnsupportedConfig(_))), "{c:?}: {r:?}");
        }
    }

    fn default_output(b: &dyn Backend) -> DeviceInfo {
        let id = default_output_id().expect("a default output device");
        b.devices().unwrap().into_iter().find(|d| d.id == id).expect("default output is listed")
    }

    #[test]
    #[ignore = "needs a real sound device"]
    fn portaudio_lists_host_apis_and_devices() {
        let _serial = serial();
        let b = pa();
        assert_eq!(b.kind(), BackendKind::PortAudio);
        let t0 = Instant::now();
        let devs = b.devices().unwrap();
        eprintln!("listed in {:?}", t0.elapsed());
        for d in &devs {
            eprintln!(
                "{} | {} | {} | {} ch | default {} Hz | 44.1k {} | 48k {}",
                d.host_api, d.id, d.name, d.max_output_channels, d.default_sample_rate,
                d.supports_44k1, d.supports_48k
            );
        }
        for want in expected_host_apis() {
            assert!(devs.iter().any(|d| d.host_api == *want), "no {want} output device");
        }
        for d in &devs {
            assert_eq!(d.backend, BackendKind::PortAudio);
            assert!(d.max_output_channels >= 1, "{} has no output channels", d.id);
            assert!(d.id.parse::<u32>().is_ok(), "id {:?} is not a device index", d.id);
            let null_pcm = d.host_api == "ALSA" && d.name == "null";
            assert!(!null_pcm, "ALSA's clockless null PCM is listed");
        }
    }

    #[test]
    #[ignore = "needs a real sound device"]
    fn portaudio_plays_one_second_of_silence() {
        let _serial = serial();
        let b = pa();
        let dev = default_output(b.as_ref());
        let rate = dev.default_sample_rate;
        let cfg = StreamConfig {
            sample_rate: rate,
            channels: 2.min(dev.max_output_channels),
            period_frames: rate / 100,
            exclusive: false,
        };
        let channels = u64::from(cfg.channels);
        let frames = Arc::new(AtomicU64::new(0));
        let f = frames.clone();
        let render: RenderFn = Box::new(move |buf: &mut [f32]| {
            buf.fill(0.0);
            f.fetch_add(buf.len() as u64 / channels, Ordering::Relaxed);
        });
        let events: EventFn = Box::new(|e| eprintln!("event: {e:?}"));
        let xruns = Arc::new(AtomicU64::new(0));
        let mut s = b.open_output(&dev.id, &cfg, render, events, xruns.clone()).unwrap();
        s.start().unwrap();
        // Count from the first callback so stream start-up time does not count against it.
        let wait = Instant::now() + Duration::from_secs(5);
        while frames.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < wait, "render never called");
            std::thread::sleep(Duration::from_millis(1));
        }
        let n0 = frames.load(Ordering::Relaxed);
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_secs(1));
        let n = frames.load(Ordering::Relaxed) - n0;
        let secs = t0.elapsed().as_secs_f64();
        let latency = s.latency_ms();
        s.stop();
        eprintln!(
            "{} ({} / {}): {n} frames in {secs:.3} s at {rate} Hz, \
             latency {latency:?} ms, xruns {}",
            dev.id,
            dev.host_api,
            dev.name,
            xruns.load(Ordering::Relaxed)
        );
        let want = 0.9 * f64::from(rate) * secs;
        assert!(n as f64 >= want, "only {n} frames in {secs:.3} s at {rate} Hz");
    }

    /// Windows: exclusive mode on the WASAPI default output opens, or says why it cannot.
    /// Elsewhere there is no WASAPI, and exclusive mode must be refused as unsupported.
    #[test]
    #[ignore = "needs a real sound device"]
    fn portaudio_wasapi_exclusive_opens_or_says_why() {
        let _serial = serial();
        let b = pa();
        let devs = b.devices().unwrap();
        let dev = if cfg!(windows) {
            let wasapi = default_output_id_on("Windows WASAPI").expect("a WASAPI default output");
            devs.into_iter().find(|d| d.id == wasapi).expect("WASAPI default output is listed")
        } else {
            default_output(b.as_ref())
        };
        let cfg = StreamConfig {
            sample_rate: dev.default_sample_rate,
            channels: 2.min(dev.max_output_channels),
            period_frames: dev.default_sample_rate / 100,
            exclusive: true,
        };
        let r = b.open_output(
            &dev.id,
            &cfg,
            Box::new(|buf: &mut [f32]| buf.fill(0.0)),
            Box::new(|e| eprintln!("event: {e:?}")),
            Arc::new(AtomicU64::new(0)),
        );
        match r {
            Ok(mut s) => {
                assert!(cfg!(windows), "exclusive mode opened on {}", dev.host_api);
                s.start().unwrap();
                std::thread::sleep(Duration::from_millis(200));
                eprintln!("{}: exclusive opened, latency {:?} ms", dev.name, s.latency_ms());
                s.stop();
            }
            Err(SoundError::UnsupportedConfig(m)) => {
                eprintln!("{}: {m}", dev.name);
                assert!(m.contains("unsupported"), "{m}");
            }
            Err(SoundError::Backend(m)) if cfg!(windows) => {
                eprintln!("{}: {m}", dev.name);
                assert!(!m.is_empty());
            }
            Err(e) => panic!("{}: unexpected error {e:?}", dev.name),
        }
    }
    #[test]
    #[ignore = "needs a real sound device"]
    fn devices_reenumerates_when_no_stream_open() {
        let _serial = serial();
        let b = pa();
        let n0 = super::reinit_count();
        let first = b.devices().unwrap();
        let second = b.devices().unwrap();
        // The first listing uses the backend's own fresh initialization.
        assert_eq!(super::reinit_count(), n0 + 1, "each later listing with no stream open re-enumerates");
        let ids = |d: &[DeviceInfo]| {
            d.iter().map(|d| (d.id.clone(), d.name.clone())).collect::<Vec<_>>()
        };
        assert_eq!(ids(&first), ids(&second));

        let dev = default_output(b.as_ref());
        let cfg = StreamConfig {
            sample_rate: dev.default_sample_rate,
            channels: 2.min(dev.max_output_channels),
            period_frames: dev.default_sample_rate / 100,
            exclusive: false,
        };
        let n1 = super::reinit_count();
        let xruns = Arc::new(AtomicU64::new(0));
        let mut s =
            b.open_output(&dev.id, &cfg, Box::new(|_| {}), Box::new(|_| {}), xruns).unwrap();
        let during = b.devices().unwrap();
        assert_eq!(super::reinit_count(), n1, "re-enumerated with a stream open");
        assert_eq!(ids(&during), ids(&first));
        s.stop();
        drop(s);
        b.devices().unwrap();
        assert_eq!(super::reinit_count(), n1 + 1, "no re-enumeration after the stream closed");
    }

    #[test]
    #[ignore = "needs a real sound device"]
    fn portaudio_opens_at_exactly_48k() {
        let _serial = serial();
        let b = super::PortAudioBackend::new().unwrap();
        let dev = default_output(&b);
        let cfg = StreamConfig {
            sample_rate: 48_000,
            channels: 2.min(dev.max_output_channels),
            period_frames: 480,
            exclusive: false,
        };
        let xruns = Arc::new(AtomicU64::new(0));
        match b.open(&dev.id, &cfg, Box::new(|_| {}), Box::new(|_| {}), xruns) {
            Ok(s) => {
                let actual = s.actual_rate().expect("stream info");
                eprintln!("{} ({}): opened at 48000 Hz, runs at {actual} Hz", dev.id, dev.name);
                assert!(super::rate_matches(48_000.0, actual), "runs at {actual} Hz");
            }
            Err(SoundError::UnsupportedConfig(m)) => {
                eprintln!("{} ({}): refused: {m}", dev.id, dev.name);
                assert!(m.contains("unsupported"), "{m}");
            }
            Err(e) => panic!("{}: {e:?}", dev.id),
        }
    }
}
