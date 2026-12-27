//! macOS port: PlayStation pads read straight from HID (`VICTORY_DUALSENSE=1`,
//! off by default): the DualSense, the DualSense Edge and the DualShock 4
//! (both revisions and Sony's wireless adapter), over USB or Bluetooth. From
//! vodka-macos e64c6ae (`crates/larp-hle/src/modules/gameinput/playstation.rs`,
//! GPL-3.0 like this crate), whose report layouts are those of Linux's
//! `hid-playstation` and `hid-sony`. Its touchpad, SDL and settings-menu
//! parts are not ported.
//!
//! Wine's HID bus has to keep the pad's raw device. With `DisableHidraw` = 1
//! in the prefix (docs/macos.md, "Game controllers") it keeps none: its
//! `is_hidraw_enabled` answers no for every device before anything else, so
//! this finds no pad, and the pad stays SDL's, an XInput pad, as before.
//! Without that value the bus drops a Sony pad's SDL device for its raw one
//! (`prefer_hidraw`), and XInput no longer lists the pad: it is read here or
//! not at all. Xbox pads stay SDL's either way (Wine's `winebus.sys`,
//! `main.c`).
//!
//! A scan thread looks for new pads every [`SCAN`]; each pad has a reader
//! thread that keeps its latest state. The host's XInput slots come first; a
//! HID pad takes the first empty slot and keeps it while that slot is free.
#![cfg_attr(not(windows), allow(dead_code))]

// `VICTORY_DS_TRIGGERS=1`: the title's trigger effects and light bar.
#[path = "gameinput_ds_effects.rs"]
pub(super) mod effects;
// `VICTORY_DS_HAPTICS=1`: the PS5 build's haptic sounds on the pad's actuators.
#[path = "gameinput_ds_haptics.rs"]
mod haptics;

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const SONY: u16 = 0x054C;
/// The DualShock 4 wireless adapter: a USB device that sends the USB reports
/// of the pad paired with it, and reports while no pad is.
const DONGLE: u16 = 0x0BA0;

/// `VICTORY_DUALSENSE=1`.
pub(super) fn wanted() -> bool {
    std::env::var("VICTORY_DUALSENSE").is_ok_and(|v| v.trim() == "1")
}

/// `VICTORY_DS_RUMBLE=1`: the title's rumble goes to a pad read over HID,
/// split as the PS5 build splits it, with the PS5's R2 notch in vehicles.
pub(super) fn rumble_wanted() -> bool {
    std::env::var("VICTORY_DS_RUMBLE").is_ok_and(|v| v.trim() == "1")
}

/// The PS5 hooks follow whether a PlayStation pad is open.
#[cfg(windows)]
fn set_open(open: bool) {
    use std::sync::atomic::Ordering;
    effects::OPEN.store(open, Ordering::Release);
    if !open {
        effects::clear();
    }
    let rumble = open && rumble_wanted();
    victory_loader::ps5_rumble::set_active(rumble);
    victory_loader::vehicle_notch::set_active(rumble && effects::wanted());
    haptics::set_active(open);
}

/// With `VICTORY_DS_HAPTICS=1`, hooks the mixer's output step for the
/// haptic sounds; the line to log. Nothing is copied or played until a
/// PlayStation pad is open.
///
/// # Safety
/// The title image of `size` bytes at `base` stays mapped and nothing of it
/// runs yet.
#[cfg(windows)]
pub(super) unsafe fn install_haptics(base: usize, size: usize) -> Option<String> {
    if !haptics::wanted() {
        return None;
    }
    // SAFETY: as this function's contract.
    Some(match unsafe { haptics::install(base, size) } {
        Ok(()) => "haptics: the PadHaptics mix group goes to channels 3 and 4 of the pad's USB audio while a PlayStation pad is open (VICTORY_DS_HAPTICS=1)".into(),
        Err(why) => format!("haptics: not installed: {why}"),
    })
}

/// With `VICTORY_DS_RUMBLE=1`, installs the PS5 rumble split and the R2
/// notch (the notch needs `VICTORY_DS_TRIGGERS=1` too: it acts through the
/// title's trigger effects); the lines to log.
///
/// # Safety
/// The title image of `size` bytes at `base` stays mapped and nothing of it
/// runs yet.
#[cfg(windows)]
pub(super) unsafe fn install_rumble(base: usize, size: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if !rumble_wanted() {
        return lines;
    }
    // SAFETY: as this function's contract.
    lines.push(match unsafe { victory_loader::ps5_rumble::install(base, size) } {
        Ok(()) => "rumble: the title's single-strength rumble is split as on the PS5 while a PlayStation pad is open (VICTORY_DS_RUMBLE=1)".into(),
        Err(why) => format!("rumble: PS5 split not installed: {why}"),
    });
    if effects::wanted() {
        // SAFETY: as this function's contract.
        lines.push(match unsafe { victory_loader::vehicle_notch::install(base, size) } {
            Ok(()) => "R2 notch: the PS5 vehicle block runs after the title's vehicle trigger producer".into(),
            Err(why) => format!("R2 notch: not installed: {why}"),
        });
    }
    lines
}

/// The pads we read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    /// The pad with this vendor and product id, `None` for anything else.
    fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            // Both revisions, and the wireless adapter.
            (SONY, 0x05C4 | 0x09CC | DONGLE) => Some(Sony::DualShock4),
            // DualSense and DualSense Edge.
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }

    /// The calibration feature report: asking for it switches a pad on
    /// Bluetooth from its short reports to the full ones.
    fn full_reports_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x02,
            Sony::DualSense => 0x05,
        }
    }

    /// The feature report with the pad's Bluetooth address at 1..7: the
    /// DualSense's on both transports, the DualShock 4's over USB only.
    fn pairing_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x12,
            Sony::DualSense => 0x09,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Sony::DualShock4 => "DualShock 4",
            Sony::DualSense => "DualSense",
        }
    }
}

/// The D-pad hat (low nibble of the first button byte): 0 up, clockwise in
/// eighths, 8 and above centred.
fn hat(value: u8) -> u32 {
    match value & 0xF {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

/// Face buttons in the first button byte, the rest in the second and third
/// (the PS and mute buttons have no console pad button). Both pads lay the
/// three bytes out alike; the DualShock 4's Share is the DualSense's Create.
const BUTTONS: [(usize, u8, u32); 11] = [
    (0, 0x10, X), // square
    (0, 0x20, A), // cross
    (0, 0x40, B), // circle
    (0, 0x80, Y), // triangle
    (1, 0x01, LEFT_SHOULDER),
    (1, 0x02, RIGHT_SHOULDER),
    (1, 0x10, VIEW), // create
    (1, 0x20, MENU), // options
    (1, 0x40, LEFT_STICK),
    (1, 0x80, RIGHT_STICK),
    (2, 0x02, VIEW), // touchpad click
];

/// Offsets of `(sticks, triggers, buttons)` inside a Sony HID input report.
fn report_offsets(pad: Sony, report_id: u8, bluetooth: bool) -> Option<(usize, usize, usize)> {
    match (pad, report_id, bluetooth) {
        (Sony::DualSense, 0x01, false) => Some((1, 5, 8)),
        (Sony::DualSense, 0x31, true) => Some((2, 6, 9)),
        (Sony::DualSense, 0x01, true) => Some((1, 8, 5)),
        (Sony::DualShock4, 0x01, _) => Some((1, 8, 5)),
        (Sony::DualShock4, 0x11, _) => Some((3, 10, 7)),
        _ => None,
    }
}

/// The pad in one input report, `None` for a report of another kind.
/// `bluetooth`: the pad is on Bluetooth, where the DualSense's full report
/// is 0x31 (one byte further in) and 0x01 is the short report it sends
/// before it is asked for the full one. The DualShock 4's 0x01 is the same
/// on both transports, and its full Bluetooth report 0x11 is that two bytes
/// further in.
fn parse(pad: Sony, report: &[u8], bluetooth: bool) -> Option<PadState> {
    let (sticks, triggers, buttons) = report_offsets(pad, *report.first()?, bluetooth)?;
    if report.len() < sticks + 4 || report.len() < triggers + 2 || report.len() < buttons + 3 {
        return None;
    }
    let bytes = &report[buttons..buttons + 3];
    // 0 to 255 with 128 centred; down is positive on the pad, up here.
    let axis = |v: u8| ((f32::from(v) - 127.5) / 127.5).clamp(-1.0, 1.0);
    Some(PadState {
        buttons: BUTTONS
            .iter()
            .filter(|&&(byte, mask, _)| bytes[byte] & mask != 0)
            .fold(hat(bytes[0]), |all, &(_, _, bit)| all | bit),
        left_trigger: f32::from(report[triggers]) / 255.0,
        right_trigger: f32::from(report[triggers + 1]) / 255.0,
        left_x: axis(report[sticks]),
        left_y: -axis(report[sticks + 1]),
        right_x: axis(report[sticks + 2]),
        right_y: -axis(report[sticks + 3]),
    })
}

/// The Bluetooth address in a pairing feature report (the address at 1..7),
/// `None` when it is too short or all zeros.
fn mac(pairing: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = pairing.get(1..7)?.try_into().ok()?;
    (mac != [0; 6]).then_some(mac)
}

/// The Bluetooth address in the serial number Windows gives a Bluetooth HID
/// device (twelve hex digits, separators allowed), in the pairing report's
/// order (last byte first).
fn serial_mac(serial: &str) -> Option<[u8; 6]> {
    let digits: Vec<u8> = serial
        .bytes()
        .filter(|c| !matches!(c, b':' | b'-'))
        .map(|c| char::from(c).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (byte, pair) in mac.iter_mut().rev().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    (mac != [0; 6]).then_some(mac)
}

/// The DualShock 4 adapter's report while no pad is paired with it: bit 2
/// of byte 31 of its 64-byte USB report (as Linux's `hid-sony` reads it).
fn dongle_empty(report: &[u8]) -> bool {
    report.len() >= 64 && report[0] == 0x01 && report[31] & 0x04 != 0
}

/// The PlayStation pad a HID device path names by its vendor and product
/// id: `vid_054c&pid_0ce6` on USB, `vid&0002054c_pid&0ce6` on Bluetooth.
fn in_path(path: &str) -> Option<Sony> {
    let path = path.to_ascii_lowercase();
    let hex = |key: &str| -> Option<u16> {
        let at = path.find(key)? + key.len();
        u16::from_str_radix(path.get(at..at + 4)?, 16).ok()
    };
    let vendor = hex("vid_").or_else(|| hex("vid&0002"))?;
    let product = hex("pid_").or_else(|| hex("pid&"))?;
    Sony::of(vendor, product)
}

/// The host's slots with the HID pads in the empty ones: a HID pad keeps the
/// slot it was given while XInput leaves that slot empty, and a new one takes
/// the first empty slot. `assigned` is which HID pad (by connection id) holds
/// which slot.
fn slots(
    mut xinput: [Option<PadState>; PADS],
    assigned: &mut [Option<u64>; PADS],
    hid: &[(u64, PadState)],
) -> [Option<PadState>; PADS] {
    for (slot, owner) in xinput.iter_mut().zip(assigned.iter_mut()) {
        if slot.is_none()
            && let Some((_, state)) = hid.iter().find(|(id, _)| Some(*id) == *owner)
        {
            *slot = Some(*state);
        } else {
            *owner = None;
        }
    }
    for &(id, state) in hid {
        if assigned.contains(&Some(id)) {
            continue;
        }
        let Some(slot) = xinput.iter().position(Option::is_none) else {
            break;
        };
        xinput[slot] = Some(state);
        assigned[slot] = Some(id);
    }
    xinput
}

#[cfg(windows)]
pub(super) use host::Hid;

#[cfg(windows)]
mod host {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{LazyLock, Mutex, PoisonError};
    use std::time::Duration;

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetSerialNumberString, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::super::{KeyState, PADS, PadState, Source, mods::PadSources};
    use super::effects::{self, Triggers};
    use super::{Sony, dongle_empty, in_path, mac, parse, serial_mac, slots};

    /// The longest a reader waits for an output report to go out before it
    /// gives up on it and reads on.
    const WRITE_MS: u32 = 100;

    /// How often to look for newly connected pads.
    const SCAN: Duration = Duration::from_secs(2);

    /// A pad in full-report mode sends reports all the time (hundreds a
    /// second); this long without one and we ask it whether it is still
    /// there. Over Bluetooth a switched-off pad can stay listed, and a read
    /// then waits for ever.
    const QUIET_MS: u32 = 500;

    struct Pad {
        /// This connection's: a pad that reconnects gets a new one.
        id: u64,
        path: Vec<u16>,
        /// The pad's Bluetooth address, the same over USB and Bluetooth: one
        /// pad seen through both is opened once.
        mac: Option<[u8; 6]>,
        /// `None` until the first report, and while the pad is silent.
        state: Option<PadState>,
        /// The motor speeds (low, high) the title asked for last
        /// (`VICTORY_DS_RUMBLE`); the reader sends them when they change.
        motors: (u16, u16),
    }

    /// Asks pad `id` to run its motors at these speeds.
    fn rumble(id: u64, motors: (u16, u16)) {
        if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
            pad.motors = motors;
        }
    }

    /// The open pads, in the order they were found.
    static PADS_OPEN: Mutex<Vec<Pad>> = Mutex::new(Vec::new());

    fn lock() -> std::sync::MutexGuard<'static, Vec<Pad>> {
        PADS_OPEN.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Paths found to be a pad already open over its other transport, with
    /// its address: not opened again on every scan while that pad is open.
    static TWINS: Mutex<Vec<(Vec<u16>, [u8; 6])>> = Mutex::new(Vec::new());

    /// The open pads' latest states with their connection ids, oldest
    /// connection first, without the silent ones; the first call starts
    /// looking for pads.
    fn pads_into(out: &mut Vec<(u64, PadState)>) {
        static STARTED: LazyLock<()> = LazyLock::new(|| {
            tracing::info!("PlayStation pads: read over HID (VICTORY_DUALSENSE=1); none is found while the prefix has DisableHidraw=1");
            std::thread::spawn(|| {
                loop {
                    scan();
                    std::thread::sleep(SCAN);
                }
            });
        });
        LazyLock::force(&STARTED);
        out.clear();
        out.extend(lock().iter().filter_map(|pad| Some((pad.id, pad.state?))));
    }

    /// The host's input with PlayStation pads read over HID in its empty
    /// slots. The title's poll asks slot 0 first: that call reads every slot
    /// once, and the others hand out what it read.
    pub(in super::super) struct Hid {
        inner: Box<dyn Source>,
        assigned: [Option<u64>; PADS],
        read: [Option<PadState>; PADS],
        scratch: Vec<(u64, PadState)>,
    }

    impl Hid {
        pub(in super::super) fn wrap(inner: Box<dyn Source>) -> Box<dyn Source> {
            Box::new(Hid {
                inner,
                assigned: [None; PADS],
                read: [None; PADS],
                scratch: Vec::new(),
            })
        }
    }

    impl Source for Hid {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            if slot == 0 {
                let xinput: [_; PADS] = std::array::from_fn(|s| self.inner.pad(s));
                pads_into(&mut self.scratch);
                self.read = slots(xinput, &mut self.assigned, &self.scratch);
            }
            self.read.get(slot).copied().flatten()
        }
        fn pad_sources(&self) -> PadSources {
            PadSources { hid: self.assigned, ..self.inner.pad_sources() }
        }
        fn keys(&mut self, menu_enabled: bool, capturing: bool) -> Vec<KeyState> {
            self.inner.keys(menu_enabled, capturing)
        }
        fn foreground(&self) -> bool {
            self.inner.foreground()
        }
        fn panel_feedback(&self) -> u64 {
            self.inner.panel_feedback()
        }
        fn scripted_keys(&mut self) -> Vec<KeyState> {
            self.inner.scripted_keys()
        }
        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            match self.assigned.get(slot).copied().flatten() {
                None => self.inner.rumble(slot, low, high),
                Some(id) if super::rumble_wanted() => rumble(id, (low, high)),
                Some(_) => {}
            }
        }
        fn mouse(&mut self, block_wheel: bool) -> PadState {
            self.inner.mouse(block_wheel)
        }
        fn leave_mouse(&mut self) {
            self.inner.leave_mouse();
        }
    }

    /// Report buffers sized for the device's top-level collection; an output
    /// report is written as long as `output`, 0 when the pad declares none.
    struct Reports {
        input: Vec<u8>,
        feature: Vec<u8>,
        output: usize,
    }

    impl Reports {
        fn for_device(handle: HANDLE) -> Option<Self> {
            let mut data = 0;
            // SAFETY: the device is open and the output is writable.
            if !unsafe { HidD_GetPreparsedData(handle, &mut data) } {
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            // SAFETY: `data` was obtained above and is released right after.
            let status = unsafe { HidP_GetCaps(data, &mut caps) };
            // SAFETY: as above; not used again.
            unsafe { HidD_FreePreparsedData(data) };
            if status != HIDP_STATUS_SUCCESS
                || caps.InputReportByteLength == 0
                || caps.FeatureReportByteLength == 0
            {
                return None;
            }
            Some(Self {
                input: vec![0; usize::from(caps.InputReportByteLength)],
                feature: vec![0; usize::from(caps.FeatureReportByteLength)],
                output: usize::from(caps.OutputReportByteLength),
            })
        }
    }

    /// Writes one output report, waiting at most [`WRITE_MS`] for it;
    /// `false` when it did not go out.
    fn write(handle: HANDLE, event: HANDLE, report: &[u8]) -> bool {
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way
        // out below waits for it to end first.
        let started = unsafe {
            WriteFile(handle, report.as_ptr(), report.len() as u32, std::ptr::null_mut(), &mut overlapped)
        };
        // SAFETY: plain query.
        if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return false;
        }
        // SAFETY: the write started above.
        if unsafe { GetOverlappedResultEx(handle, &overlapped, &mut put, WRITE_MS, 0) } != 0 {
            return true;
        }
        // SAFETY: cancel the write and wait for it to end, so nothing reads
        // the report once we return.
        unsafe {
            CancelIoEx(handle, &overlapped);
            GetOverlappedResult(handle, &overlapped, &mut put, 1);
        }
        false
    }

    /// What the reader sent its pad last.
    struct Sent {
        motors: (u16, u16),
        triggers: Triggers,
        lightbar: Option<[u8; 3]>,
        failed: bool,
    }

    /// Sends the pad what the title wants now when it differs from what was
    /// sent: the motors (`VICTORY_DS_RUMBLE`), the trigger effects and the
    /// light bar (`VICTORY_DS_TRIGGERS`).
    fn send(handle: HANDLE, event: HANDLE, kind: Sony, bluetooth: bool, output: usize, motors: (u16, u16), sent: &mut Sent) {
        let (effects_on, rumble_on) = (effects::wanted(), super::rumble_wanted());
        if output == 0 || event.is_null() || !(effects_on || rumble_on) {
            return;
        }
        let motors = if rumble_on { motors } else { (0, 0) };
        let (triggers, lightbar) = if effects_on {
            (effects::triggers(), effects::lightbar())
        } else {
            (Triggers::default(), None)
        };
        let new_lightbar = lightbar.is_some() && lightbar != sent.lightbar;
        if motors == sent.motors && triggers == sent.triggers && !new_lightbar {
            return;
        }
        let outgoing = effects::transition(sent.triggers, triggers);
        let report = effects::output_report(kind, bluetooth, output, motors, outgoing, lightbar);
        *sent = Sent { motors, triggers, lightbar, failed: sent.failed };
        if !write(handle, event, &report) && !sent.failed {
            sent.failed = true;
            tracing::info!(pad = kind.name(), bluetooth, "a PlayStation pad output report did not go out");
        }
    }

    /// Releases both triggers (the pad keeps the last effect it was sent,
    /// even from an earlier run) and stops the motors.
    fn release(handle: HANDLE, event: HANDLE, kind: Sony, bluetooth: bool, output: usize) {
        if output == 0 || event.is_null() || !(effects::wanted() || super::rumble_wanted()) {
            return;
        }
        let off = Triggers { left: effects::effect_off(), right: effects::effect_off() };
        let _ = write(handle, event, &effects::output_report(kind, bluetooth, output, (0, 0), off, None));
    }

    /// Feature report `id` into `buffer`, `false` when the pad did not
    /// answer (over Bluetooth that also tells whether it is still there).
    fn feature(handle: HANDLE, id: u8, buffer: &mut [u8]) -> bool {
        buffer.fill(0);
        buffer[0] = id;
        // SAFETY: the buffer is as long as we say.
        unsafe { HidD_GetFeature(handle, buffer.as_mut_ptr().cast(), buffer.len() as u32) }
    }

    /// The pad's Bluetooth address, `None` when it does not tell.
    fn address(handle: HANDLE, pad: Sony, bluetooth: bool, buffer: &mut [u8]) -> Option<[u8; 6]> {
        if pad == Sony::DualShock4 && bluetooth {
            let mut serial = [0u16; 128];
            // SAFETY: the buffer is as long as we say, in bytes.
            let ok = unsafe {
                HidD_GetSerialNumberString(
                    handle,
                    serial.as_mut_ptr().cast(),
                    size_of_val(&serial) as u32,
                )
            };
            let end = serial.iter().position(|&c| c == 0).unwrap_or(serial.len());
            return ok
                .then(|| serial_mac(&String::from_utf16_lossy(&serial[..end])))
                .flatten();
        }
        feature(handle, pad.pairing_feature(), buffer)
            .then(|| mac(buffer))
            .flatten()
    }

    /// Opens the pads not open yet, each with a reader thread.
    fn scan() {
        let paths = hid_paths();
        {
            let pads = lock();
            TWINS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(path, mac)| {
                    paths.contains(path) && pads.iter().any(|pad| pad.mac == Some(*mac))
                });
        }
        for path in paths {
            let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
            if in_path(&lower).is_none() {
                continue;
            }
            if lock().iter().any(|pad| pad.path == path)
                || TWINS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|(twin, _)| *twin == path)
            {
                continue;
            }
            let Some((handle, mut reports, pad, dongle)) = open(&path) else {
                continue;
            };
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            // A paired pad that is switched off can still be listed, and the
            // adapter without a pad: neither answers.
            if !feature(handle, pad.full_reports_feature(), &mut reports.feature) {
                tracing::debug!(path = %lower, pad = pad.name(), "PlayStation pad listed but not answering");
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            }
            let mac = address(handle, pad, bluetooth, &mut reports.feature);
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = {
                let mut pads = lock();
                let twin = mac.is_some() && pads.iter().any(|open| open.mac == mac);
                (!twin).then(|| {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    pads.push(Pad {
                        id,
                        path: path.clone(),
                        mac,
                        state: None,
                        motors: (0, 0),
                    });
                    id
                })
            };
            let Some(id) = id else {
                tracing::info!(path = %lower, pad = pad.name(), bluetooth, "PlayStation pad already open over the other transport");
                if let Some(mac) = mac {
                    TWINS
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((path, mac));
                }
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            };
            tracing::info!(path = %lower, pad = pad.name(), bluetooth, "PlayStation pad connected over HID");
            super::set_open(true);
            let raw = handle as usize;
            if let Err(error) = std::thread::Builder::new()
                .name("PlayStation pad reader".into())
                .spawn(move || read(raw as HANDLE, id, pad, dongle, bluetooth, reports))
            {
                lock().retain(|open| open.id != id);
                // SAFETY: just opened, and no reader has it.
                unsafe { CloseHandle(handle) };
                tracing::warn!(%error, "could not start a PlayStation pad reader");
            }
        }
    }

    /// Reads reports until the pad goes away, then forgets it.
    fn read(handle: HANDLE, id: u64, kind: Sony, dongle: bool, bluetooth: bool, mut reports: Reports) {
        let set = |state: Option<PadState>| {
            if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
                pad.state = state;
            }
        };
        // SAFETY: unnamed manual-reset events; no security attributes.
        let (event, wrote) = unsafe {
            (
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
            )
        };
        let output = reports.output;
        // A pad keeps the last trigger effect it was sent, even from a run
        // that ended with one set: release both first.
        release(handle, wrote, kind, bluetooth, output);
        let mut sent = Sent { motors: (0, 0), triggers: Triggers::default(), lightbar: None, failed: false };
        let why = 'pad: loop {
            if event.is_null() {
                break 'pad "no event";
            }
            let motors = lock().iter().find(|pad| pad.id == id).map_or((0, 0), |pad| pad.motors);
            send(handle, wrote, kind, bluetooth, output, motors, &mut sent);
            // SAFETY: plain data; only the event is set.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event;
            let mut got = 0;
            // SAFETY: the buffer and `overlapped` outlive the read: every way
            // out below waits for it to end first.
            let started = unsafe {
                ReadFile(
                    handle,
                    reports.input.as_mut_ptr(),
                    reports.input.len() as u32,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            };
            // SAFETY: plain query.
            if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break 'pad "read failed";
            }
            loop {
                // SAFETY: the read started above.
                let done =
                    unsafe { GetOverlappedResultEx(handle, &overlapped, &mut got, QUIET_MS, 0) };
                if done != 0 {
                    if got == 0 {
                        break 'pad "read nothing";
                    }
                    break;
                }
                // SAFETY: plain query.
                if unsafe { GetLastError() } != WAIT_TIMEOUT {
                    break 'pad "read failed";
                }
                // Silent: whatever was held is not held any more, and the pad
                // may be gone without the read failing.
                set(None);
                if !feature(handle, kind.full_reports_feature(), &mut reports.feature) {
                    // SAFETY: cancel the read and wait for it to end, so
                    // nothing writes into the input buffer once we return.
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                        GetOverlappedResult(handle, &overlapped, &mut got, 1);
                    }
                    break 'pad "not answering";
                }
            }
            let report = &reports.input[..got as usize];
            if dongle && dongle_empty(report) {
                set(None);
            } else if let Some(state) = parse(kind, report, bluetooth) {
                set(Some(state));
            }
        };
        tracing::info!(why, pad = kind.name(), bluetooth, "PlayStation pad disconnected");
        release(handle, wrote, kind, bluetooth, output);
        {
            let mut pads = lock();
            pads.retain(|pad| pad.id != id);
            if pads.is_empty() {
                super::set_open(false);
            }
        }
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            for e in [event, wrote] {
                if !e.is_null() {
                    CloseHandle(e);
                }
            }
            CloseHandle(handle);
        }
    }

    /// The pad at `path` opened for reading and writing, which pad it is and
    /// whether it is the DualShock 4 adapter; `None` for anything else.
    fn open(path: &[u16]) -> Option<(HANDLE, Reports, Sony, bool)> {
        let mut name = path.to_vec();
        name.push(0);
        // SAFETY: a terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: an open device and room for its attributes.
        let ours = unsafe { HidD_GetAttributes(handle, &mut attributes) }
            .then(|| Sony::of(attributes.VendorID, attributes.ProductID))
            .flatten();
        if let Some(pad) = ours
            && let Some(reports) = Reports::for_device(handle)
        {
            let dongle = attributes.ProductID == super::DONGLE;
            return Some((handle, reports, pad, dongle));
        }
        // SAFETY: just opened.
        unsafe { CloseHandle(handle) };
        None
    }

    /// Stand: what a scan for pads costs (wall and this thread's CPU), and
    /// for each PlayStation pad listed, opening it and 5 s of reading its
    /// reports as the reader does (nothing is written to the pad). Run with
    /// `tools/macos/test-wine.sh -p victory-hle --lib -- hid_cost --ignored
    /// --nocapture` in a prefix without `DisableHidraw`.
    #[test]
    #[ignore]
    fn hid_cost() {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
        let cpu = || {
            let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            // SAFETY: four writable FILETIMEs.
            unsafe { GetThreadTimes(GetCurrentThread(), &mut t[0], &mut t[1], &mut t[2], &mut t[3]) };
            let v = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
            (v(t[2]) + v(t[3])) as f64 / 1e4 // ms
        };
        let _ = hid_paths();
        let n = 50;
        let (t0, c0) = (std::time::Instant::now(), cpu());
        let mut listed = 0;
        let mut sony = 0;
        for _ in 0..n {
            let paths = hid_paths();
            listed = paths.len();
            sony = paths.iter().filter(|p| in_path(&String::from_utf16_lossy(p)).is_some()).count();
        }
        let wall = t0.elapsed().as_secs_f64() * 1e3 / f64::from(n);
        let own = (cpu() - c0) / f64::from(n);
        eprintln!("SCAN_COST n={n} hid_devices={listed} sony={sony} wall_ms_per_scan={wall:.3} thread_cpu_ms_per_scan={own:.3} share_of_a_core_at_2s={:.5}", wall / 2000.0);
        for path in hid_paths() {
            let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
            let Some(kind) = in_path(&lower) else { continue };
            let (t0, c0) = (std::time::Instant::now(), cpu());
            let opened = open(&path);
            let answered = opened.as_ref().map(|(h, r, k, _)| {
                let mut f = r.feature.clone();
                let ok = feature(*h, k.full_reports_feature(), &mut f);
                // SAFETY: just opened here.
                unsafe { CloseHandle(*h) };
                (ok, r.input.len(), r.output)
            });
            eprintln!(
                "SONY_OPEN path={lower} kind={kind:?} opened={} answered={answered:?} wall_ms={:.3} thread_cpu_ms={:.3}",
                opened.is_some(),
                t0.elapsed().as_secs_f64() * 1e3,
                cpu() - c0
            );
            // Read only, 5 s, as the reader does (no output report is sent).
            let Some((handle, mut reports, kind, _)) = open(&path) else { continue };
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            let mut f = reports.feature.clone();
            feature(handle, kind.full_reports_feature(), &mut f);
            // SAFETY: an unnamed manual-reset event.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            let (t0, c0) = (std::time::Instant::now(), cpu());
            let (mut count, mut parsed, mut last) = (0u32, 0u32, None);
            while t0.elapsed() < Duration::from_secs(5) {
                // SAFETY: plain data; only the event is set.
                let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
                ov.hEvent = event;
                let mut got = 0;
                // SAFETY: buffer and `ov` outlive the read, waited for below.
                let started = unsafe { ReadFile(handle, reports.input.as_mut_ptr(), reports.input.len() as u32, std::ptr::null_mut(), &mut ov) };
                // SAFETY: plain query.
                if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                    break;
                }
                // SAFETY: the read started above.
                if unsafe { GetOverlappedResultEx(handle, &ov, &mut got, QUIET_MS, 0) } == 0 {
                    // SAFETY: cancel and wait, as the reader does.
                    unsafe {
                        CancelIoEx(handle, &ov);
                        GetOverlappedResult(handle, &ov, &mut got, 1);
                    }
                    break;
                }
                count += 1;
                if let Some(s) = parse(kind, &reports.input[..got as usize], bluetooth) {
                    parsed += 1;
                    last = Some(s);
                }
            }
            let secs = t0.elapsed().as_secs_f64();
            let used = cpu() - c0;
            eprintln!(
                "SONY_READ bluetooth={bluetooth} reports={count} per_s={:.0} parsed={parsed} thread_cpu_ms={used:.1} share_of_a_core={:.4} last={last:?}",
                f64::from(count) / secs,
                used / (secs * 1e3)
            );
            // SAFETY: ours.
            unsafe {
                CloseHandle(event);
                CloseHandle(handle);
            }
        }
    }

    /// Stand (for the haptics plan): the audio render endpoints WASAPI lists
    /// under Wine, the DualSense's mix format, and a 1 s stream of silence on
    /// it in shared mode. Nothing audible is written.
    #[test]
    #[ignore]
    fn wasapi_dualsense_endpoint() {
        use windows::Win32::Foundation::PROPERTYKEY;
        use windows::Win32::Media::Audio::{
            AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient,
            IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
        };
        use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
        };
        use windows::Win32::System::Variant::VT_LPWSTR;
        use windows::core::GUID;
        /// `PKEY_Device_FriendlyName`.
        const FRIENDLY_NAME: PROPERTYKEY =
            PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
        // SAFETY: COM calls with parameters built here; properties and mix
        // formats are read, then freed; the render buffer is written only
        // between GetBuffer and ReleaseBuffer, with zeros.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).unwrap();
            let count = list.GetCount().unwrap();
            eprintln!("WASAPI render endpoints: {count}");
            for i in 0..count {
                let Ok(device) = list.Item(i) else { continue };
                let name = match device.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&FRIENDLY_NAME)) {
                    Ok(mut value) => {
                        let inner = &value.Anonymous.Anonymous;
                        let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                            inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let _ = PropVariantClear(&mut value);
                        name
                    }
                    Err(e) => format!("<no name: {e}>"),
                };
                let client: IAudioClient = match device.Activate(CLSCTX_ALL, None) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("WASAPI endpoint {i} name={name:?} activate failed: {e}");
                        continue;
                    }
                };
                let format = client.GetMixFormat().unwrap();
                let f = *format;
                let sub = (f.wFormatTag == 0xfffe && f.cbSize >= 22)
                    .then(|| (format as *const u8).add(24).cast::<GUID>().read_unaligned());
                let (tag, channels, rate, bits) = (f.wFormatTag, f.nChannels, f.nSamplesPerSec, f.wBitsPerSample);
                eprintln!("WASAPI endpoint {i} name={name:?} mix: tag={tag:#x} channels={channels} rate={rate} bits={bits} subformat={sub:?}");
                let dualsense = name.contains("DualSense") || name.contains("Wireless Controller");
                if !dualsense {
                    CoTaskMemFree(Some(format as *const _));
                    continue;
                }
                let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 400_000, 0, format, None);
                CoTaskMemFree(Some(format as *const _));
                if let Err(e) = init {
                    eprintln!("WASAPI DualSense: Initialize failed: {e}");
                    continue;
                }
                let size = client.GetBufferSize().unwrap();
                let render: IAudioRenderClient = client.GetService().unwrap();
                client.Start().unwrap();
                let t0 = std::time::Instant::now();
                let mut written = 0u64;
                while t0.elapsed() < Duration::from_secs(1) {
                    std::thread::sleep(Duration::from_millis(5));
                    let padding = client.GetCurrentPadding().unwrap();
                    let free = size - padding;
                    if free == 0 {
                        continue;
                    }
                    let data = render.GetBuffer(free).unwrap();
                    std::ptr::write_bytes(data, 0, free as usize * usize::from(channels) * usize::from(bits / 8));
                    render.ReleaseBuffer(free, 0).unwrap();
                    written += u64::from(free);
                }
                let _ = client.Stop();
                eprintln!("WASAPI DualSense: 1 s of silence played: buffer={size} frames, written={written} frames ({:.0}/s)", written as f64 / t0.elapsed().as_secs_f64());
            }
        }
    }

    /// The device paths of the HID devices present, without terminators.
    fn hid_paths() -> Vec<Vec<u16>> {
        let mut paths = Vec::new();
        // SAFETY: plain queries into buffers we own; the list is destroyed
        // before returning.
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == INVALID_HANDLE_VALUE as isize {
                return paths;
            }
            for index in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..std::mem::zeroed()
                };
                if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface)
                    == 0
                {
                    break;
                }
                let mut size = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    std::ptr::null_mut(),
                    0,
                    &mut size,
                    std::ptr::null_mut(),
                );
                if size == 0 {
                    continue;
                }
                // u64s keep the detail's alignment.
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let detail = buffer
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    detail,
                    size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let room = (size as usize
                    - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                    / 2;
                let wide = std::slice::from_raw_parts(start, room);
                let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
                paths.push(wide[..end].to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playstation_pad_is_found_by_its_device_path() {
        let usb = r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let bluetooth = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ds4 = r"\\?\HID#VID_054C&PID_09CC#7&bb&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let xbox = r"\\?\HID#VID_045E&PID_0B13&IG_00#7&cc&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(usb), Some(Sony::DualSense));
        assert_eq!(in_path(bluetooth), Some(Sony::DualSense));
        assert_eq!(in_path(ds4), Some(Sony::DualShock4));
        assert_eq!(in_path(xbox), None);
    }

    #[test]
    fn a_dualsense_usb_report_reads_as_a_pad() {
        let mut r = [0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&[255, 0, 128, 128]); // left stick right and up
        r[5] = 255; // L2 full
        r[6] = 0;
        r[8] = 0x20 | 0x08; // cross, hat centred
        r[9] = 0x02 | 0x20; // R1, options
        let pad = parse(Sony::DualSense, &r, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT_SHOULDER | MENU);
        assert_eq!(pad.left_trigger, 1.0);
        assert_eq!(pad.right_trigger, 0.0);
        assert_eq!(pad.left_x, 1.0);
        assert_eq!(pad.left_y, 1.0);
        assert!(pad.right_x.abs() < 0.01);
        // Bluetooth full report: everything one byte further in.
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[2..6].copy_from_slice(&[128, 128, 0, 255]);
        bt[9] = 0x06; // hat left
        let pad = parse(Sony::DualSense, &bt, true).unwrap();
        assert_eq!(pad.buttons, LEFT);
        assert_eq!(pad.right_x, -1.0);
        assert_eq!(pad.right_y, -1.0);
        // The short Bluetooth report has the buttons before the triggers.
        let mut short = [0u8; 10];
        short[0] = 0x01;
        short[5] = 0x08 | 0x80; // triangle
        assert_eq!(parse(Sony::DualSense, &short, true).unwrap().buttons, Y);
        // Another report kind, or one too short.
        assert!(parse(Sony::DualSense, &[0x05, 0, 0], false).is_none());
        assert!(parse(Sony::DualSense, &[0x01, 0, 0], false).is_none());
    }

    #[test]
    fn addresses_from_pairing_and_serial() {
        assert_eq!(mac(&[0x09, 1, 2, 3, 4, 5, 6]), Some([1, 2, 3, 4, 5, 6]));
        assert_eq!(mac(&[0x09, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(serial_mac("a0:b1:c2:d3:e4:f5"), Some([0xf5, 0xe4, 0xd3, 0xc2, 0xb1, 0xa0]));
        assert_eq!(serial_mac("nope"), None);
        let mut empty = [0u8; 64];
        empty[0] = 0x01;
        empty[31] = 0x04;
        assert!(dongle_empty(&empty));
    }

    #[test]
    fn hid_pads_fill_empty_slots_and_keep_them() {
        let pad = |buttons| PadState {
            buttons,
            ..Default::default()
        };
        let mut assigned = [None; PADS];
        // XInput has slot 0; the HID pad takes slot 1.
        let out = slots([Some(pad(A)), None, None, None], &mut assigned, &[(7, pad(B))]);
        assert_eq!(out, [Some(pad(A)), Some(pad(B)), None, None]);
        assert_eq!(assigned, [None, Some(7), None, None]);
        // XInput's pad goes: the HID pad stays in slot 1.
        let out = slots([None; PADS], &mut assigned, &[(7, pad(X))]);
        assert_eq!(out, [None, Some(pad(X)), None, None]);
        // XInput takes slot 1: the HID pad moves to the first empty one.
        let out = slots([None, Some(pad(A)), None, None], &mut assigned, &[(7, pad(X))]);
        assert_eq!(out, [Some(pad(X)), Some(pad(A)), None, None]);
        assert_eq!(assigned, [Some(7), None, None, None]);
        // The HID pad goes.
        let out = slots([None; PADS], &mut assigned, &[]);
        assert_eq!(out, [None; PADS]);
        assert_eq!(assigned, [None; PADS]);
    }
}
