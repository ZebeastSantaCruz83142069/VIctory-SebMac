//! mac (`VICTORY_AUDIO_STEADY=1`, off by default): Wine wakes the title's
//! spatial mixer, and its `BeginUpdatingAudioObjects` then fails with
//! `AUDCLNT_E_BUFFER_TOO_LARGE` when a full period does not fit in the
//! buffer yet; after about three of those the title stops asking for sound.
//! The host's spatial stream is wrapped, and that one failure is retried
//! every millisecond for up to 40 ms before the title is told. Any other
//! result goes back at once. `VICTORY_AUDIO_STEADY=count` wraps and counts
//! without retrying (the failures as the title meets them).
//!
//! After winmac's c7590ae "Retry full Wine spatial audio buffers" as of
//! ab1d7f8 (GPL-3.0, crates/winmac-hle/src/modules/audio/steady.rs), without
//! its sleep or thread priority changes. Static 48 kHz objects can use
//! the separate buffered output in [`queued`] (`VICTORY_SPATIAL_QUEUE=1`).
//!
//! A line every 10 s while something changed: streams opened, the calls
//! that met a full buffer, those a retry got through and those that still
//! failed (handed to the title), the longest wait.

mod queued;

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::Audio::{
    AUDCLNT_E_BUFFER_TOO_LARGE, AudioObjectType, DEVICE_STATE, EDataFlow, ERole, IAudioFormatEnumerator, IMMDevice,
    IMMDevice_Impl, IMMDeviceCollection, IMMDeviceCollection_Impl, IMMDeviceEnumerator, IMMDeviceEnumerator_Impl, IMMNotificationClient,
    ISpatialAudioClient, ISpatialAudioClient_Impl, ISpatialAudioObject, ISpatialAudioObjectRenderStream,
    ISpatialAudioObjectRenderStream_Impl, ISpatialAudioObjectRenderStreamBase, ISpatialAudioObjectRenderStreamBase_Impl,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX, STGM};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, Interface, PCWSTR, PWSTR, Ref, Result, implement};

/// How long a full buffer is waited out before the title is told.
const RETRY_FOR: Duration = Duration::from_millis(40);

/// What `VICTORY_AUDIO_STEADY` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    /// Wrapped and counted, the failure handed on at once.
    Count,
    /// Wrapped, counted and retried.
    Retry,
}

fn parse(v: Option<&str>) -> Mode {
    match v {
        Some("1") => Mode::Retry,
        Some("count") => Mode::Count,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("VICTORY_AUDIO_STEADY").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(?mode, "VICTORY_AUDIO_STEADY: the host's spatial audio streams wrapped");
        }
        mode
    })
}

/// Whether the host's enumerator is wrapped ([`wrap`]).
pub(super) fn on() -> bool {
    mode() != Mode::Off || queued::enabled()
}

/// Streams opened; calls that met a full buffer; of them those a retry got
/// through and those that still failed; the longest wait (µs, since the line
/// before).
static STREAMS: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);
static WAITED: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);
static MAX_WAIT_US: AtomicU64 = AtomicU64::new(0);

/// The line every 10 s, when a count moved since the one before.
fn maybe_report() {
    static LAST: Mutex<Option<(Instant, [u64; 4])>> = Mutex::new(None);
    let now = [STREAMS.load(Relaxed), FULL.load(Relaxed), WAITED.load(Relaxed), LOST.load(Relaxed)];
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, _)) if at.elapsed() < Duration::from_secs(10) => return,
        Some((_, seen)) if seen == now => return,
        _ => {}
    }
    *last = Some((Instant::now(), now));
    drop(last);
    tracing::info!(
        streams = now[0],
        full = now[1],
        waited_out = now[2],
        lost = now[3],
        longest_wait_ms = MAX_WAIT_US.swap(0, Relaxed) as f64 / 1000.0,
        retry = mode() == Mode::Retry,
        "spatial audio (VICTORY_AUDIO_STEADY): calls that met a full buffer, a retry got through, handed to the title failed"
    );
}

/// The host's enumerator, its render devices' spatial streams kept steady.
pub(super) fn wrap(host: IMMDeviceEnumerator) -> IMMDeviceEnumerator {
    SteadyEnumerator { host }.into()
}

#[implement(IMMDeviceEnumerator)]
struct SteadyEnumerator {
    host: IMMDeviceEnumerator,
}

impl IMMDeviceEnumerator_Impl for SteadyEnumerator_Impl {
    fn EnumAudioEndpoints(&self, flow: EDataFlow, mask: DEVICE_STATE) -> Result<IMMDeviceCollection> {
        // SAFETY: a plain call on the host's live enumerator.
        let host = unsafe { self.host.EnumAudioEndpoints(flow, mask) }?;
        // Its devices wrapped too, as the default one is (winmac hands these on as they are).
        Ok(SteadyCollection { host }.into())
    }
    fn GetDefaultAudioEndpoint(&self, flow: EDataFlow, role: ERole) -> Result<IMMDevice> {
        // SAFETY: as above.
        let device = unsafe { self.host.GetDefaultAudioEndpoint(flow, role) }?;
        Ok(SteadyDevice { host: device }.into())
    }
    fn GetDevice(&self, id: &PCWSTR) -> Result<IMMDevice> {
        // SAFETY: as above, with the title's id.
        let device = unsafe { self.host.GetDevice(*id) }?;
        Ok(SteadyDevice { host: device }.into())
    }
    fn RegisterEndpointNotificationCallback(&self, client: Ref<IMMNotificationClient>) -> Result<()> {
        // SAFETY: as above, with the title's callback.
        unsafe { self.host.RegisterEndpointNotificationCallback(client.as_ref()) }
    }
    fn UnregisterEndpointNotificationCallback(&self, client: Ref<IMMNotificationClient>) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.UnregisterEndpointNotificationCallback(client.as_ref()) }
    }
}

#[implement(IMMDeviceCollection)]
struct SteadyCollection {
    host: IMMDeviceCollection,
}

impl IMMDeviceCollection_Impl for SteadyCollection_Impl {
    fn GetCount(&self) -> Result<u32> {
        // SAFETY: a plain call on the host's live collection.
        unsafe { self.host.GetCount() }
    }
    fn Item(&self, index: u32) -> Result<IMMDevice> {
        // SAFETY: as above.
        let device = unsafe { self.host.Item(index) }?;
        Ok(SteadyDevice { host: device }.into())
    }
}

#[implement(IMMDevice)]
struct SteadyDevice {
    host: IMMDevice,
}

impl IMMDevice_Impl for SteadyDevice_Impl {
    fn Activate(&self, iid: *const GUID, context: CLSCTX, params: *const PROPVARIANT, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's GUID, out pointer and parameters, passed to the host's live device.
        unsafe {
            if *iid != ISpatialAudioClient::IID {
                return (Interface::vtable(&self.host).Activate)(Interface::as_raw(&self.host), iid, context, params, out).ok();
            }
            let client: ISpatialAudioClient = self.host.Activate(context, (!params.is_null()).then_some(params))?;
            let wrapped: ISpatialAudioClient = SteadyClient { device: self.host.clone(), host: client }.into();
            *out = wrapped.into_raw();
        }
        Ok(())
    }
    fn OpenPropertyStore(&self, access: STGM) -> Result<IPropertyStore> {
        // SAFETY: a plain call on the host's live device.
        unsafe { self.host.OpenPropertyStore(access) }
    }
    fn GetId(&self) -> Result<PWSTR> {
        // SAFETY: as above.
        unsafe { self.host.GetId() }
    }
    fn GetState(&self) -> Result<DEVICE_STATE> {
        // SAFETY: as above.
        unsafe { self.host.GetState() }
    }
}

// Static speaker fallback from WinMac (see queued.rs and NOTICE.md).
/// Static speaker directions when the host has no positions. LFE is non-directional.
#[allow(non_upper_case_globals)]
pub(super) fn speaker_position(kind: AudioObjectType) -> Option<(f32, f32, f32)> {
    use windows::Win32::Media::Audio::*;
    // cos(30°) keeps the front and rear pairs on the unit circle.
    let a = 0.8660254;
    // 1 / sqrt(3) normalizes the diagonal height channels.
    let b = 0.57735026;
    Some(match kind {
        AudioObjectType_FrontLeft => (-0.5, 0., -a),
        AudioObjectType_FrontRight => (0.5, 0., -a),
        AudioObjectType_FrontCenter => (0., 0., -1.),
        AudioObjectType_LowFrequency => (0., 0., 0.),
        AudioObjectType_SideLeft => (-1., 0., 0.),
        AudioObjectType_SideRight => (1., 0., 0.),
        AudioObjectType_BackLeft => (-0.5, 0., a),
        AudioObjectType_BackRight => (0.5, 0., a),
        AudioObjectType_BackCenter => (0., 0., 1.),
        AudioObjectType_TopFrontLeft => (-b, b, -b),
        AudioObjectType_TopFrontRight => (b, b, -b),
        AudioObjectType_TopBackLeft => (-b, b, b),
        AudioObjectType_TopBackRight => (b, b, b),
        AudioObjectType_BottomFrontLeft => (-b, -b, -b),
        AudioObjectType_BottomFrontRight => (b, -b, -b),
        AudioObjectType_BottomBackLeft => (-b, -b, b),
        AudioObjectType_BottomBackRight => (b, -b, b),
        _ => return None,
    })
}

#[implement(ISpatialAudioClient)]
struct SteadyClient {
    device: IMMDevice,
    host: ISpatialAudioClient,
}

impl ISpatialAudioClient_Impl for SteadyClient_Impl {
    fn GetStaticObjectPosition(&self, kind: AudioObjectType, x: *mut f32, y: *mut f32, z: *mut f32) -> Result<()> {
        if queued::enabled() && (x.is_null() || y.is_null() || z.is_null()) {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's out pointers, passed to the host's live client.
        let result = unsafe { self.host.GetStaticObjectPosition(kind, x, y, z) };
        if queued::enabled()
            && matches!(&result, Err(e) if e.code() == windows::Win32::Foundation::E_NOTIMPL)
            && let Some(position) = speaker_position(kind)
        {
            // SAFETY: all three caller-provided outputs are non-null.
            unsafe { (*x, *y, *z) = position; }
            return Ok(());
        }
        result
    }
    fn GetNativeStaticObjectTypeMask(&self) -> Result<AudioObjectType> {
        // SAFETY: a plain call on the host's live client.
        unsafe { self.host.GetNativeStaticObjectTypeMask() }
    }
    fn GetMaxDynamicObjectCount(&self) -> Result<u32> {
        // SAFETY: as above.
        unsafe { self.host.GetMaxDynamicObjectCount() }
    }
    fn GetSupportedAudioObjectFormatEnumerator(&self) -> Result<IAudioFormatEnumerator> {
        // SAFETY: as above.
        unsafe { self.host.GetSupportedAudioObjectFormatEnumerator() }
    }
    fn GetMaxFrameCount(&self, format: *const WAVEFORMATEX) -> Result<u32> {
        // SAFETY: the title's format, passed on.
        unsafe {
            let native = self.host.GetMaxFrameCount(format)?;
            // A later activation can fall back to Wine, even for a supported
            // format. Advertise enough space for either backend.
            Ok(if queued::enabled() && queued::supports(format) {
                native.max(queued::FRAMES)
            } else { native })
        }
    }
    fn IsAudioObjectFormatSupported(&self, format: *const WAVEFORMATEX) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.IsAudioObjectFormatSupported(format) }
    }
    fn IsSpatialAudioStreamAvailable(&self, stream: *const GUID, params: *const PROPVARIANT) -> Result<()> {
        // SAFETY: the title's GUID and parameters, passed on.
        unsafe { self.host.IsSpatialAudioStreamAvailable(stream, (!params.is_null()).then_some(params)) }
    }
    fn ActivateSpatialAudioStream(&self, params: *const PROPVARIANT, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's parameters go to the host's live client; the stream it makes is wrapped and
        // handed out as the interface the title asked for.
        unsafe {
            if *iid != ISpatialAudioObjectRenderStream::IID {
                return (Interface::vtable(&self.host).ActivateSpatialAudioStream)(Interface::as_raw(&self.host), params, iid, out)
                    .ok();
            }
            *out = std::ptr::null_mut();
            if queued::enabled() {
                match queued::open(&self.device, params, || self.host.GetMaxDynamicObjectCount()) {
                    Ok(Some(stream)) => {
                        *out = stream.into_raw();
                        return Ok(());
                    }
                    Ok(None) => tracing::debug!("Spatial format needs the host renderer"),
                    Err(error) => tracing::warn!(?error, "Buffered output unavailable, using the host spatial renderer"),
                }
            }
            let stream: ISpatialAudioObjectRenderStream = self.host.ActivateSpatialAudioStream(params)?;
            STREAMS.fetch_add(1, Relaxed);
            let wrapped: ISpatialAudioObjectRenderStream = SteadyStream { host: stream }.into();
            *out = wrapped.into_raw();
            Ok(())
        }
    }
}

#[implement(ISpatialAudioObjectRenderStream)]
struct SteadyStream {
    host: ISpatialAudioObjectRenderStream,
}

impl ISpatialAudioObjectRenderStreamBase_Impl for SteadyStream_Impl {
    fn GetAvailableDynamicObjectCount(&self) -> Result<u32> {
        // SAFETY: a plain call on the host's live stream.
        unsafe { self.host.GetAvailableDynamicObjectCount() }
    }
    fn GetService(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        // SAFETY: the title's GUID and out pointer, passed on.
        unsafe {
            let base: ISpatialAudioObjectRenderStreamBase = self.host.cast()?;
            (Interface::vtable(&base).GetService)(Interface::as_raw(&base), iid, out).ok()
        }
    }
    fn Start(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Start() }
    }
    fn Stop(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Stop() }
    }
    fn Reset(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Reset() }
    }
    fn BeginUpdatingAudioObjects(&self, available: *mut u32, frames: *mut u32) -> Result<()> {
        maybe_report();
        retry_full(mode() == Mode::Retry, RETRY_FOR, || {
            // SAFETY: the title's output pointers stay live for the synchronous call.
            unsafe { self.host.BeginUpdatingAudioObjects(available, frames) }
        })
    }
    fn EndUpdatingAudioObjects(&self) -> Result<()> {
        // SAFETY: a plain call on the host's live stream.
        unsafe { self.host.EndUpdatingAudioObjects() }
    }
}

impl ISpatialAudioObjectRenderStream_Impl for SteadyStream_Impl {
    fn ActivateSpatialAudioObject(&self, kind: AudioObjectType) -> Result<ISpatialAudioObject> {
        // SAFETY: a plain call on the host's live stream.
        unsafe { self.host.ActivateSpatialAudioObject(kind) }
    }
}

fn is_full(result: &Result<()>) -> bool {
    matches!(result, Err(e) if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE)
}

/// `begin`, and while it meets a full buffer and `enabled`, again every
/// millisecond for up to `budget`.
fn retry_full(enabled: bool, budget: Duration, mut begin: impl FnMut() -> Result<()>) -> Result<()> {
    let mut result = begin();
    if !is_full(&result) {
        return result;
    }
    FULL.fetch_add(1, Relaxed);
    let start = Instant::now();
    while enabled && start.elapsed() < budget {
        std::thread::sleep(Duration::from_millis(1));
        result = begin();
        if !is_full(&result) {
            WAITED.fetch_add(1, Relaxed);
            MAX_WAIT_US.fetch_max(start.elapsed().as_micros() as u64, Relaxed);
            return result;
        }
    }
    LOST.fetch_add(1, Relaxed);
    MAX_WAIT_US.fetch_max(start.elapsed().as_micros() as u64, Relaxed);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_read() {
        assert_eq!(parse(None), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("1")), Mode::Retry);
        assert_eq!(parse(Some("count")), Mode::Count);
    }

    #[test]
    fn a_full_buffer_for_a_while_is_waited_out() {
        let mut calls = 0;
        retry_full(true, RETRY_FOR, || {
            calls += 1;
            if calls < 3 { Err(AUDCLNT_E_BUFFER_TOO_LARGE.into()) } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(calls, 3);
    }

    #[test]
    fn a_full_buffer_goes_back_when_off_or_past_the_budget() {
        for (enabled, budget) in [(false, RETRY_FOR), (true, Duration::ZERO)] {
            let mut calls = 0;
            let error = retry_full(enabled, budget, || {
                calls += 1;
                Err(AUDCLNT_E_BUFFER_TOO_LARGE.into())
            })
            .unwrap_err();
            assert_eq!(error.code(), AUDCLNT_E_BUFFER_TOO_LARGE);
            assert_eq!(calls, 1);
        }
        // Full for good: tried for the budget, then handed on.
        let (mut calls, began) = (0, Instant::now());
        assert!(is_full(&retry_full(true, Duration::from_millis(10), || {
            calls += 1;
            Err(AUDCLNT_E_BUFFER_TOO_LARGE.into())
        })));
        assert!(calls > 1 && began.elapsed() >= Duration::from_millis(10));
    }

    #[test]
    fn other_errors_and_success_go_back_at_once() {
        for code in [Err(E_POINTER.into()), Ok(())] {
            let mut calls = 0;
            let result = retry_full(true, RETRY_FOR, || {
                calls += 1;
                code.clone()
            });
            assert_eq!(result.is_ok(), code.is_ok());
            assert_eq!(calls, 1);
        }
    }
}
