//! macOS port: DualSense haptics (`VICTORY_DS_HAPTICS=1` with
//! `VICTORY_DUALSENSE=1`, off by default): the PS5 build's haptic sounds,
//! played on the controller's actuators over USB. From vodka-macos e64c6ae
//! (`crates/larp-hle/src/modules/gameinput/haptics.rs`, GPL-3.0 like this
//! crate), which took it from lobomfz/VIctory-xmem#273.
//!
//! Sounds meant for the pad's actuators carry effect route 7, which both
//! builds' mixers send to the `PadHaptics` mix group: per channel, a buffer
//! of 256 floats each mixer frame (pointers at group+0x670, channel count at
//! group+0x7d0). The PS5 build hands that stereo submix to its pad's haptics
//! port; the Xbox build gives the group no output, so it reaches nothing.
//!
//! A hook in front of the mixer's per-group output step (`+0x4e59960`, run on
//! the title's mixer thread once a mixer frame for each live group; Series
//! 1.0.2.1 only, its 17 first bytes checked first) copies that group's two
//! channels into a ring while a PlayStation pad is open; a thread of ours
//! plays the ring on channels 3 and 4 (the actuators) of the controller's
//! 4-channel USB audio endpoint, "DualSense Wireless Controller", through
//! WASAPI in shared mode (under Wine: 4 channels, 32-bit float, 48 kHz on the
//! M1 Max, `wasapi_dualsense_endpoint`). Channels 1 and 2 (the pad's
//! speaker) stay silent. Gain +8 dB, `VICTORY_DS_HAPTICS_GAIN_DB` overrides
//! it (-24 to +24): in play the group peaks near -5 dBFS (vodka's reading).
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The mixer's per-group output step (title offset) and its first 17 bytes
/// (`push rsi; push rdi; push rbx; sub rsp, 0xa0; mov rsi, [rcx+0x7b0]`, all
/// position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00, 0x00,
];
/// The mix group manager (a pointer, title offset) and the `PadHaptics`
/// group's index (u16).
const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
/// In the manager: group count (u32) and the groups (pointer).
const GROUP_COUNT: usize = 0x14;
const GROUPS: usize = 0x18;
const GROUP_SIZE: usize = 0x820;
/// In a group: channel buffer pointers and channel count.
const GROUP_BUFFERS: usize = 0x670;
const GROUP_CHANNELS: usize = 0x7d0;

/// Samples per channel in a mixer frame.
const FRAME: usize = 256;
/// The mixer's and the controller's rate.
const RATE: u32 = 48_000;
/// Ring capacity in stereo frames (~85 ms); older audio is dropped beyond it.
const RING: usize = 4096;
/// Most frames kept waiting for the player (~43 ms).
const BACKLOG: usize = 2048;
const DEFAULT_GAIN_DB: f32 = 8.0;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// The hook is in place.
static HOOKED: AtomicBool = AtomicBool::new(false);
/// A PlayStation pad is open: the hook copies, the player plays.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PLAYER_STARTED: AtomicBool = AtomicBool::new(false);
/// Linear gain, as f32 bits.
static GAIN: AtomicU32 = AtomicU32::new(0);

/// `VICTORY_DS_HAPTICS=1`.
pub(super) fn wanted() -> bool {
    std::env::var("VICTORY_DS_HAPTICS").is_ok_and(|v| v.trim() == "1")
}

/// Stereo frames from the mixer to the player.
struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![[0.0; 2]; capacity].into_boxed_slice(),
            start: 0,
            len: 0,
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                self.start = (self.start + 1) % cap;
                self.len -= 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
        }
    }

    /// Takes up to `out.len()` frames; returns how many.
    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    /// Drops the oldest frames beyond `max`, so latency stays bounded when
    /// the mixer runs a little faster than the controller.
    fn trim(&mut self, max: usize) {
        if self.len > max {
            let extra = self.len - max;
            self.start = (self.start + extra) % self.data.len();
            self.len = max;
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

static RING_STATE: Mutex<Option<Ring>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Ring>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes `frames` (stereo, before gain) into `out`, an interleaved buffer of
/// `channels` channels, on channels 3 and 4; every other channel is zero.
fn interleave(frames: &[[f32; 2]], gain: f32, channels: usize, out: &mut [f32]) {
    out.fill(0.0);
    if channels < 4 {
        return;
    }
    for (frame, o) in frames.iter().zip(out.chunks_exact_mut(channels)) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
}

/// The linear gain for `VICTORY_DS_HAPTICS_GAIN_DB`'s text: +8 dB when it is
/// unset or not a number, clamped to -24..+24 dB.
fn gain_from_text(text: Option<&str>) -> f32 {
    let db = text
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|db| db.is_finite())
        .unwrap_or(DEFAULT_GAIN_DB)
        .clamp(-24.0, 24.0);
    10f32.powf(db / 20.0)
}

/// Turns copying and playing on or off (a PlayStation pad came or went); the
/// player starts with the first pad.
pub(super) fn set_active(open: bool) {
    if !HOOKED.load(Ordering::Acquire) {
        return;
    }
    if !open {
        ACTIVE.store(false, Ordering::Release);
        if let Some(ring) = lock().as_mut() {
            ring.clear();
        }
        return;
    }
    ACTIVE.store(true, Ordering::Release);
    #[cfg(windows)]
    if !PLAYER_STARTED.swap(true, Ordering::AcqRel) {
        *lock() = Some(Ring::new(RING));
        match std::thread::Builder::new().name("DualSense haptics".into()).spawn(player::run) {
            Ok(_) => tracing::info!(
                gain_db = format_args!("{:.1}", 20.0 * f32::from_bits(GAIN.load(Ordering::Relaxed)).log10()),
                "haptics: a PlayStation pad is open; the PadHaptics submix goes to its actuators"
            ),
            Err(error) => {
                PLAYER_STARTED.store(false, Ordering::Release);
                tracing::warn!(%error, "haptics: the player thread did not start");
            }
        }
    }
}

/// The `PadHaptics` group, once the title has made it.
///
/// # Safety
/// The title's image is mapped at `base`.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the
    // title's, alive while its mixer runs.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0).then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

/// In front of the mixer's per-group output step.
unsafe extern "system" fn output_step(group: usize) -> usize {
    if ACTIVE.load(Ordering::Relaxed) {
        let base = IMAGE.load(Ordering::Relaxed);
        // SAFETY: the title's group, on its mixer thread, after the frame's mix.
        unsafe {
            if pad_haptics_group(base) == Some(group) {
                take(group);
            }
        }
    }
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: our trampoline runs the displaced prologue and jumps back.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(original)(group) }
}

/// Copies the group's frame into the ring.
///
/// # Safety
/// `group` is the title's `PadHaptics` group, during its output step.
unsafe fn take(group: usize) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        let channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32) as usize;
        static DESCRIBED: AtomicBool = AtomicBool::new(false);
        if !DESCRIBED.swap(true, Ordering::Relaxed) {
            tracing::info!(group = format_args!("{group:#x}"), channels, "haptics: first PadHaptics frame");
        }
        if channels == 0 {
            return;
        }
        let buffers = (group + GROUP_BUFFERS) as *const *const f32;
        let left = *buffers;
        let right = if channels >= 2 { *buffers.add(1) } else { left };
        if left.is_null() || right.is_null() {
            return;
        }
        let left = std::slice::from_raw_parts(left, FRAME);
        let right = std::slice::from_raw_parts(right, FRAME);
        if let Some(ring) = lock().as_mut() {
            ring.push(left, right);
        }
    }
}

/// Puts the hook in front of the mixer's output step: an absolute jump over
/// its first 17 bytes to [`output_step`], which calls a copy of them that
/// jumps back after them. Nothing else changes until a pad is open.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub(super) unsafe fn install(base: usize, size: usize) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc,
        VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if OUTPUT_STEP + OUTPUT_PROLOGUE.len() > size {
        return Err("the image is too small (another build?)");
    }
    let at = base + OUTPUT_STEP;
    // SAFETY: inside the mapped image (checked above); nothing runs yet.
    if unsafe { std::slice::from_raw_parts(at as *const u8, OUTPUT_PROLOGUE.len()) } != OUTPUT_PROLOGUE {
        return Err("the mixer's output step is not the expected code (another build?)");
    }
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    // SAFETY: a fresh page of our own for the trampoline.
    let trampoline = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
    if trampoline.is_null() {
        return Err("no page for the trampoline");
    }
    // SAFETY: our page: the displaced prologue, then a jump back after it;
    // made executable once written.
    unsafe {
        std::ptr::copy_nonoverlapping(OUTPUT_PROLOGUE.as_ptr(), trampoline, OUTPUT_PROLOGUE.len());
        let back = jump(at + OUTPUT_PROLOGUE.len());
        std::ptr::copy_nonoverlapping(back.as_ptr(), trampoline.add(OUTPUT_PROLOGUE.len()), back.len());
        let mut old = 0;
        VirtualProtect(trampoline.cast(), 4096, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), trampoline.cast(), 64);
    }
    GAIN.store(gain_from_text(std::env::var("VICTORY_DS_HAPTICS_GAIN_DB").ok().as_deref()).to_bits(), Ordering::Relaxed);
    TRAMPOLINE.store(trampoline as usize, Ordering::Release);
    IMAGE.store(base, Ordering::Release);
    let mut patch = [0xCCu8; OUTPUT_PROLOGUE.len()];
    patch[..14].copy_from_slice(&jump(output_step as unsafe extern "system" fn(usize) -> usize as usize));
    let mut old = 0;
    // SAFETY: the title's function head (checked above), made writable for
    // the write and given its protection back; nothing runs yet.
    unsafe {
        if VirtualProtect(at as *const _, patch.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err("the mixer's code would not become writable");
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), at as *mut u8, patch.len());
        VirtualProtect(at as *const _, patch.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, patch.len());
    }
    HOOKED.store(true, Ordering::Release);
    Ok(())
}

/// Plays the ring on the controller's audio endpoint.
#[cfg(windows)]
pub(super) mod player {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::GUID;

    use super::{ACTIVE, BACKLOG, GAIN, RATE, interleave, lock};

    /// `PKEY_Device_FriendlyName`.
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    /// Buffer asked of WASAPI and how full we keep it.
    const BUFFER_HNS: i64 = 400_000;
    const TARGET_FRAMES: u32 = RATE / 1000 * 25;
    const FLOAT_TAG: u16 = 3;
    const EXTENSIBLE_TAG: u16 = 0xfffe;
    /// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
    const FLOAT_SUBTYPE: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub(in super::super) fn run() {
        // SAFETY: COM on this thread of ours.
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::warn!(error = %e, "haptics: no COM; not played");
            return;
        }
        let mut announced = false;
        loop {
            if ACTIVE.load(Ordering::Acquire) {
                // SAFETY: COM calls with parameters built here.
                match unsafe { find() } {
                    Ok(Some((device, name))) => {
                        announced = false;
                        // SAFETY: as above.
                        if let Err(e) = unsafe { play(&device, &name, None) } {
                            tracing::warn!(error = %e, "haptics: playback stopped; looking for the controller again");
                        }
                    }
                    Ok(None) if !announced => {
                        tracing::warn!("haptics: no 4-channel DualSense audio endpoint (connect it by USB); looking again every few seconds");
                        announced = true;
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!(error = %e, "haptics: could not list audio endpoints"),
                }
            }
            if let Some(ring) = lock().as_mut() {
                ring.clear();
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    /// Whether an endpoint name is the controller's.
    pub(in super::super) fn is_dualsense(name: &str) -> bool {
        name.contains("DualSense") || name.contains("Wireless Controller")
    }

    /// The controller's endpoint: a render endpoint by its name, with 4 channels.
    ///
    /// # Safety
    /// COM is initialised on this thread.
    pub(in super::super) unsafe fn find() -> windows::core::Result<Option<(IMMDevice, String)>> {
        // SAFETY: COM calls with parameters built here; the property and the
        // mix format are read, then freed.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..list.GetCount()? {
                let Ok(device) = list.Item(i) else { continue };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else { continue };
                let Ok(mut value) = store.GetValue(&FRIENDLY_NAME) else { continue };
                let inner = &value.Anonymous.Anonymous;
                let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                    inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = PropVariantClear(&mut value);
                if !is_dualsense(&name) {
                    continue;
                }
                let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else { continue };
                let Ok(format) = client.GetMixFormat() else { continue };
                if format.is_null() {
                    continue;
                }
                let channels = (*format).nChannels;
                CoTaskMemFree(Some(format as *const _));
                if channels == 4 {
                    return Ok(Some((device, name)));
                }
            }
            Ok(None)
        }
    }

    /// Plays the ring on `device` until a pad is no longer open, or until
    /// `until` (the stand).
    ///
    /// # Safety
    /// COM is initialised on this thread; `device` is a render endpoint.
    pub(in super::super) unsafe fn play(device: &IMMDevice, name: &str, until: Option<Instant>) -> windows::core::Result<()> {
        // SAFETY: COM calls with parameters built here; the render buffer is
        // written only between `GetBuffer` and `ReleaseBuffer`.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            if format.is_null() {
                return Ok(());
            }
            let f = *format;
            let float = f.wFormatTag == FLOAT_TAG
                || (f.wFormatTag == EXTENSIBLE_TAG
                    && f.cbSize >= 22
                    && (format as *const u8).add(24).cast::<GUID>().read_unaligned() == FLOAT_SUBTYPE);
            let channels = usize::from(f.nChannels);
            let (rate, bits) = (f.nSamplesPerSec, f.wBitsPerSample);
            let result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            if !(float && bits == 32 || !float && bits == 16) {
                tracing::warn!(bits, float, "haptics: the controller's mix format is not 32-bit float or 16-bit; not played");
                return Ok(());
            }
            if rate != RATE {
                tracing::warn!(rate, "haptics: the controller's rate is not 48 kHz; haptics play off pitch");
            }
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            tracing::info!(name, channels, rate, bits, buffer = size, "haptics: playing on the controller's channels 3 and 4 (VICTORY_DS_HAPTICS=1)");
            let target = TARGET_FRAMES.min(size);
            let mut frames = vec![[0f32; 2]; size as usize];
            let mut mixed = vec![0f32; size as usize * channels];
            loop {
                std::thread::sleep(Duration::from_millis(3));
                let open = ACTIVE.load(Ordering::Acquire);
                if until.map_or(!open, |t| Instant::now() >= t) {
                    break;
                }
                let padding = client.GetCurrentPadding()?;
                if padding >= target {
                    continue;
                }
                let want = (target - padding) as usize;
                let got = {
                    let mut guard = lock();
                    let Some(ring) = guard.as_mut() else { break };
                    ring.trim(BACKLOG);
                    ring.pop_into(&mut frames[..want])
                };
                // Nothing to play: the endpoint runs dry (it plays silence)
                // rather than add latency ahead of the next haptic sound.
                if got > 0 {
                    let data = render.GetBuffer(got as u32)?;
                    let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                    let out = &mut mixed[..got * channels];
                    interleave(&frames[..got], gain, channels, out);
                    if float {
                        std::ptr::copy_nonoverlapping(out.as_ptr(), data.cast::<f32>(), out.len());
                    } else {
                        let data = std::slice::from_raw_parts_mut(data.cast::<i16>(), out.len());
                        for (d, &s) in data.iter_mut().zip(out.iter()) {
                            *d = (s * 32767.0) as i16;
                        }
                    }
                    render.ReleaseBuffer(got as u32, 0)?;
                }
            }
            let _ = client.Stop();
            Ok(())
        }
    }

    /// Stand: the player's own path for 1 s on the controller, fed a ring
    /// of zeros (nothing audible, nothing on the actuators). Needs the pad on
    /// USB; no title.
    #[test]
    #[ignore]
    fn haptics_player_plays_silence() {
        // SAFETY: COM on the test thread; the calls as the player makes them.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let (device, name) = find().unwrap().expect("a 4-channel DualSense endpoint (pad on USB)");
            let mut ring = super::Ring::new(super::RING);
            let zeros = [0f32; super::FRAME];
            for _ in 0..(super::RATE as usize / super::FRAME) {
                ring.push(&zeros, &zeros);
            }
            *lock() = Some(ring);
            super::GAIN.store(super::gain_from_text(None).to_bits(), Ordering::Relaxed);
            let t0 = Instant::now();
            play(&device, &name, Some(t0 + Duration::from_secs(1))).unwrap();
            let left = lock().as_ref().map_or(0, |r| r.len);
            eprintln!("HAPTICS_STAND endpoint={name:?} played_s={:.2} frames_left_in_ring={left}", t0.elapsed().as_secs_f64());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_order_and_drops_oldest() {
        let mut r = Ring::new(4);
        r.push(&[1.0, 2.0, 3.0], &[-1.0, -2.0, -3.0]);
        r.push(&[4.0, 5.0], &[-4.0, -5.0]);
        let mut out = [[0.0; 2]; 8];
        assert_eq!(r.pop_into(&mut out), 4);
        assert_eq!(out[..4], [[2.0, -2.0], [3.0, -3.0], [4.0, -4.0], [5.0, -5.0]]);
        assert_eq!(r.pop_into(&mut out), 0);
        r.push(&[1.0, 2.0, 3.0], &[0.0; 3]);
        r.trim(1);
        assert_eq!(r.pop_into(&mut out), 1);
        assert_eq!(out[0], [3.0, 0.0]);
        r.push(&[1.0], &[1.0]);
        r.clear();
        assert_eq!(r.pop_into(&mut out), 0);
    }

    #[test]
    fn interleaves_on_channels_3_and_4() {
        let mut out = [9.0f32; 8];
        interleave(&[[0.1, -0.2], [0.5, 0.9]], 2.0, 4, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.2, -0.4, 0.0, 0.0, 1.0, 1.0]);
        let mut out = [9.0f32; 4];
        interleave(&[[0.1, 0.2], [0.3, 0.4]], 1.0, 2, &mut out);
        assert_eq!(out, [0.0; 4], "fewer than 4 channels: nothing is played");
    }

    #[test]
    fn gain_is_clamped() {
        let db = |db: f32| 10f32.powf(db / 20.0);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(close(gain_from_text(None), db(8.0)));
        assert!(close(gain_from_text(Some(" 0 ")), 1.0));
        assert!(close(gain_from_text(Some("40")), db(24.0)));
        assert!(close(gain_from_text(Some("x")), db(8.0)));
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_names() {
        assert!(player::is_dualsense("DualSense Wireless Controller"));
        assert!(player::is_dualsense("Speakers (Wireless Controller)"));
        assert!(!player::is_dualsense("Динамики MacBook Pro"));
    }
}
