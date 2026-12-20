//! macOS port: the title's own PS5 trigger effects and light bar on a
//! DualSense read over HID (`VICTORY_DS_TRIGGERS=1` with
//! `VICTORY_DUALSENSE=1`, off by default), and the output report that
//! carries them with the motors. From vodka-macos e64c6ae
//! (`gameinput/playstation.rs` and `gameinput/ps5_trigger.rs`, GPL-3.0 like
//! this crate), which took the effect handler and the kinds from
//! lobomfz/VIctory-xmem#273; the report layouts are Linux's
//! `hid-playstation` and `hid-sony`.
//!
//! The Xbox build builds the same pad effects as the PS5 build and hands
//! them to its pad class's apply (slot 22 of its table), which drops the
//! ones its pad has no hardware for. A hook in that slot (Series 1.0.2.1
//! only; the slot is checked first) keeps the last effect for each trigger
//! and the light bar's colour, then runs the original. A trigger without an
//! effect of the title's takes the level `SetRumble` gives it (slot 0x50,
//! `params[2]`/`params[3]`) as a vibration.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::Sony;

/// `VICTORY_DS_TRIGGERS=1`.
pub(in super::super) fn wanted() -> bool {
    std::env::var("VICTORY_DS_TRIGGERS").is_ok_and(|v| v.trim() == "1")
}

/// One adaptive-trigger effect: the eleven bytes the output report carries
/// (mode, then ten parameters). Mode 0 is no effect.
pub(super) type Trigger = [u8; 11];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    pub left: Trigger,
    pub right: Trigger,
}

/// Releases a trigger's motor (mode 0x05).
pub(super) const fn effect_off() -> Trigger {
    [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Whether a PlayStation pad is open (set by the HID scan): the effects
/// are kept and sent only then.
pub(in super::super) static OPEN: AtomicBool = AtomicBool::new(false);

/// The title's own effects (from the hook) and the `SetRumble` levels.
static HOOKED: Mutex<Triggers> = Mutex::new(Triggers { left: [0; 11], right: [0; 11] });
static LEVELS: Mutex<Triggers> = Mutex::new(Triggers { left: [0; 11], right: [0; 11] });
/// The light bar colour the title's effects asked for last (target 4: type
/// 1 sets the colour from +0x10, type 2 puts the default back).
static LIGHTBAR: Mutex<Option<[u8; 3]>> = Mutex::new(None);
/// The colour the PS5 build puts back with a type 2 effect on the light bar.
const LIGHTBAR_DEFAULT: [u8; 3] = [0, 0, 0x40];

fn get<T: Copy>(slot: &Mutex<T>) -> T {
    *slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The effects to send now: each trigger's own effect from the title when
/// it has one, else its `SetRumble` level.
pub(super) fn triggers() -> Triggers {
    if !OPEN.load(Ordering::Acquire) {
        return Triggers::default();
    }
    per_trigger(get(&HOOKED), get(&LEVELS))
}

/// The light bar colour the title asked for, `None` before it asked.
pub(super) fn lightbar() -> Option<[u8; 3]> {
    if OPEN.load(Ordering::Acquire) { get(&LIGHTBAR) } else { None }
}

/// The title's trigger levels from `SetRumble`.
pub(in super::super) fn set_levels(left: f32, right: f32) {
    if !OPEN.load(Ordering::Acquire) {
        return;
    }
    *LEVELS.lock().unwrap_or_else(PoisonError::into_inner) = Triggers {
        left: vibration(left),
        right: vibration(right),
    };
}

/// Forgets every effect (the last pad went away).
pub(super) fn clear() {
    *HOOKED.lock().unwrap_or_else(PoisonError::into_inner) = Triggers::default();
    *LEVELS.lock().unwrap_or_else(PoisonError::into_inner) = Triggers::default();
    *LIGHTBAR.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Each trigger's effect: the title's own when it has one on that trigger,
/// else the level `SetRumble` carries for it. The title keeps an effect
/// until it changes or releases it, so an effect on one trigger must not
/// hide the other trigger's level.
fn per_trigger(built: Triggers, levels: Triggers) -> Triggers {
    let pick = |own: Trigger, level: Trigger| if own[0] != 0 { own } else { level };
    Triggers {
        left: pick(built.left, levels.left),
        right: pick(built.right, levels.right),
    }
}

/// What to send after `sent` to get `wanted`: a trigger whose effect went
/// gets an explicit release (mode 0x05), or the pad keeps it.
pub(super) fn transition(sent: Triggers, wanted: Triggers) -> Triggers {
    let step = |prev: Trigger, next: Trigger| -> Trigger {
        if next[0] != 0 {
            next
        } else if prev[0] != 0 && prev[0] != 0x05 {
            effect_off()
        } else {
            [0u8; 11]
        }
    };
    Triggers {
        left: step(sent.left, wanted.left),
        right: step(sent.right, wanted.right),
    }
}

/// The same force on all ten zones (`force` 0..=7).
fn zone_effect(mode: u8, force: u8, frequency: u8) -> Trigger {
    let mut effect = [0u8; 11];
    effect[0] = mode;
    effect[1] = 0xFF;
    effect[2] = 0x03;
    let force = u32::from(force.min(7));
    let bits = (0..10).fold(0u32, |bits, zone| bits | force << (3 * zone));
    effect[3..7].copy_from_slice(&bits.to_le_bytes());
    effect[9] = frequency;
    effect
}

/// A `SetRumble` trigger level (0..=1) as a trigger vibration (0x26) at 28 to
/// 80 Hz. A level whose force rounds to 0 is no effect: the pad would latch
/// an all-zones effect with force 0 as resistance level 1.
fn vibration(level: f32) -> Trigger {
    if level.is_nan() || level <= 0.0 {
        return [0u8; 11];
    }
    let clamped = level.min(1.0);
    let force = (clamped * 7.0).round() as u8;
    if force == 0 {
        return [0u8; 11];
    }
    zone_effect(0x26, force, (28.0 + clamped * 52.0).round() as u8)
}

/// A trigger effect as the title describes it (the PS5 build's kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Off,
    /// Resistance from `position` (0-9) on, `strength` 1-8.
    Feedback { position: u8, strength: u8 },
    /// Resistance between `start` (2-7) and `end` (start+1..=8) that gives way.
    Weapon { start: u8, end: u8, strength: u8 },
    /// Vibration from `position` (0-9) on.
    Vibration { position: u8, amplitude: u8, frequency: u8 },
    /// Resistance per zone, 0-8 each.
    MultiFeedback([u8; 10]),
    /// Vibration per zone, amplitude 0-8 each, at `frequency` Hz.
    MultiVibration { frequency: u8, amplitudes: [u8; 10] },
    /// Resistance rising (or falling) from `start` to `end`.
    Slope { start: u8, end: u8, start_strength: u8, end_strength: u8 },
}

/// The pad's eleven bytes for `effect`.
fn encode(effect: Effect) -> Trigger {
    let mut out = [0u8; 11];
    let zones = |out: &mut Trigger, mode: u8, strengths: &[u8; 10]| {
        let (mut active, mut force) = (0u16, 0u32);
        for (i, &s) in strengths.iter().enumerate() {
            if s > 0 {
                active |= 1 << i;
                force |= u32::from((s.min(8) - 1) & 7) << (3 * i);
            }
        }
        if active == 0 {
            out[0] = 0x05;
            return;
        }
        out[0] = mode;
        out[1..3].copy_from_slice(&active.to_le_bytes());
        out[3..7].copy_from_slice(&force.to_le_bytes());
    };
    let from = |position: u8, value: u8| {
        let mut s = [0u8; 10];
        for z in s.iter_mut().skip(usize::from(position.min(9))) {
            *z = value;
        }
        s
    };
    match effect {
        Effect::Off => out[0] = 0x05,
        Effect::Feedback { position, strength } => zones(&mut out, 0x21, &from(position, strength)),
        Effect::Weapon { start, end, strength } => {
            let start = start.clamp(2, 7);
            let end = end.clamp(start + 1, 8);
            if strength == 0 {
                out[0] = 0x05;
            } else {
                let mask: u16 = (1 << start) | (1 << end);
                out[0] = 0x25;
                out[1..3].copy_from_slice(&mask.to_le_bytes());
                out[3] = (strength.min(8) - 1) & 7;
            }
        }
        Effect::Vibration { position, amplitude, frequency } => {
            if frequency == 0 {
                out[0] = 0x05;
            } else {
                zones(&mut out, 0x26, &from(position, amplitude));
                if out[0] == 0x26 {
                    out[9] = frequency;
                }
            }
        }
        Effect::MultiFeedback(s) => zones(&mut out, 0x21, &s),
        Effect::MultiVibration { frequency, amplitudes } => {
            if frequency == 0 {
                out[0] = 0x05;
            } else {
                zones(&mut out, 0x26, &amplitudes);
                if out[0] == 0x26 {
                    out[9] = frequency;
                }
            }
        }
        Effect::Slope { start, end, start_strength, end_strength } => {
            let start = start.min(8);
            let end = end.clamp(start + 1, 9);
            let slope = (f32::from(end_strength) - f32::from(start_strength)) / f32::from(end - start);
            let mut s = [0u8; 10];
            for (i, z) in s.iter_mut().enumerate() {
                let i = i as u8;
                if i >= start {
                    *z = if i <= end {
                        (f32::from(start_strength) + slope * f32::from(i - start)).round() as u8
                    } else {
                        end_strength
                    };
                }
            }
            zones(&mut out, 0x21, &s);
        }
    }
    out
}

/// The effect of `kind` with the values `v` (the object from +0x10), `None`
/// for a kind that is not a trigger's.
fn decode(kind: i32, v: &[u8; 16]) -> Option<Effect> {
    Some(match kind {
        2 => Effect::Off,
        3 => Effect::Feedback { position: v[0], strength: v[1] },
        4 => Effect::Weapon { start: v[0], end: v[1], strength: v[2] },
        5 => Effect::Vibration { position: v[0], amplitude: v[1], frequency: v[2] },
        7 => Effect::MultiFeedback(v[..10].try_into().ok()?),
        8 => Effect::Slope { start: v[0], end: v[1], start_strength: v[2], end_strength: v[3] },
        9 => Effect::MultiVibration { frequency: v[0], amplitudes: v[1..11].try_into().ok()? },
        _ => return None,
    })
}

/// CRC-32 (IEEE) as Sony's Bluetooth output reports carry it.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// The output report that sets the motors (`low` the left, heavy one; `high`
/// the right, light one) and, on a DualSense, the trigger effects and the
/// light bar. Over Bluetooth it is 78 bytes ending in its CRC (seeded with
/// 0xA2, the HID output header), padded with zeros to `length` (Windows
/// takes a write as long as the device's longest output report).
pub(super) fn output_report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    (low, high): (u16, u16),
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
) -> Vec<u8> {
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    let min_usb = if pad == Sony::DualSense && lightbar.is_some() { 48 } else { 32 };
    let mut r = vec![0u8; if bluetooth { 78 } else { length.max(min_usb) }];
    // Where the part both transports share (flags, then the motors) starts.
    let common = match (pad, bluetooth) {
        (Sony::DualSense, false) => {
            r[0] = 0x02;
            1
        }
        (Sony::DualSense, true) => {
            r[0] = 0x31;
            r[2] = 0x10; // the tag Sony's driver sends
            3
        }
        (Sony::DualShock4, false) => {
            r[0] = 0x05;
            1
        }
        (Sony::DualShock4, true) => {
            r[0] = 0x11;
            r[1] = 0xC0; // a HID report, with a CRC
            3
        }
    };
    // DualSense: compatible vibration and haptics select. DualShock 4: motors.
    r[common] = match pad {
        Sony::DualSense => 0x03,
        Sony::DualShock4 => 0x01,
    };
    let motors = match pad {
        Sony::DualSense => common + 2,
        Sony::DualShock4 => common + 3,
    };
    r[motors] = high;
    r[motors + 1] = low;
    match pad {
        Sony::DualSense => {
            if triggers.right[0] != 0 {
                r[common] |= 0x04;
                r[common + 10..common + 21].copy_from_slice(&triggers.right);
            }
            if triggers.left[0] != 0 {
                r[common] |= 0x08;
                r[common + 21..common + 32].copy_from_slice(&triggers.left);
            }
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 46
            {
                r[common + 1] |= 0x04; // light bar control
                r[common + 38] |= 0x02; // light bar setup
                r[common + 41] = 0x02; // LEDs on at once
                r[common + 44] = red;
                r[common + 45] = green;
                r[common + 46] = blue;
            }
        }
        Sony::DualShock4 => {
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 7
            {
                r[common] |= 0x02;
                r[common + 5] = red;
                r[common + 6] = green;
                r[common + 7] = blue;
            }
        }
    }
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

/// Where the title's pad class apply lives in the 1.0.2.1 image, and the
/// table slot that holds it.
const APPLY_RVA: usize = 0xc1_6250;
const APPLY_SLOT_RVA: usize = 0x65f_1cf0;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// Points the title's pad apply at [`apply`]; Series 1.0.2.1 only (the slot
/// must hold the expected function).
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub(in super::super) unsafe fn install(base: usize, size: usize) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    if APPLY_SLOT_RVA + 8 > size {
        return Err("the image is too small (another build?)");
    }
    let slot = (base + APPLY_SLOT_RVA) as *mut usize;
    // SAFETY: the slot is in the mapped image's read-only data.
    if unsafe { slot.read_unaligned() } != base + APPLY_RVA {
        return Err("the pad apply slot is not this build's");
    }
    IMAGE.store(base, Ordering::Release);
    IMAGE_SIZE.store(size, Ordering::Release);
    let mut old = 0;
    // SAFETY: inside the mapped image; protection put back below.
    if unsafe { VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) } == 0 {
        return Err("the pad apply slot would not become writable");
    }
    // SAFETY: writable now; `IMAGE` is set before the hook can run.
    unsafe {
        slot.write_unaligned(apply as *const () as usize);
        VirtualProtect(slot.cast(), 8, old, &mut old);
    }
    Ok(())
}

#[cfg(windows)]
unsafe extern "system" fn apply(pad: *mut std::ffi::c_void, list: *const std::ffi::c_void) -> u8 {
    // The R2 notch (`VICTORY_DS_RUMBLE`) reads the pad's right trigger.
    victory_loader::vehicle_notch::set_pad(pad as usize);
    let base = IMAGE.load(Ordering::Acquire);
    // SAFETY: the slot held this function until `install` replaced it.
    let original: unsafe extern "system" fn(*mut std::ffi::c_void, *const std::ffi::c_void) -> u8 =
        unsafe { std::mem::transmute(base + APPLY_RVA) };
    // SAFETY: forwarded from the title's call.
    let result = unsafe { original(pad, list) };
    if OPEN.load(Ordering::Acquire) {
        // SAFETY: the list is the title's, and `capture` checks every pointer.
        unsafe { capture(base, IMAGE_SIZE.load(Ordering::Acquire), list) };
    }
    result
}

/// Logs each effect kind and target the first time the title sends it.
fn note_target(kind: i32, target: u32) {
    static SEEN: Mutex<Vec<(i32, u32)>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() < 64 && !seen.contains(&(kind, target)) {
        seen.push((kind, target));
        tracing::info!(kind, target, "DualSense: first effect of this kind for this target (0/1 motors, 2 L2, 3 R2, 4 light bar)");
    }
}

/// Reads the effect objects the title built (`{ pointer, count }` at `list`)
/// and keeps the last one of each trigger and the light bar's colour. The
/// title sends an effect when it changes, not every frame.
///
/// # Safety
/// `list` is what the title passed its pad apply.
#[cfg(windows)]
unsafe fn capture(base: usize, size: usize, list: *const std::ffi::c_void) {
    if list.is_null() {
        return;
    }
    // SAFETY: the title passes this layout.
    let (objects, count) = unsafe {
        (
            list.cast::<*const *const std::ffi::c_void>().read_unaligned(),
            list.cast::<u8>().add(8).cast::<u32>().read_unaligned(),
        )
    };
    if objects.is_null() || count == 0 || count > 64 {
        return;
    }
    let in_image = |address: usize, len: usize| address >= base && address.saturating_add(len) <= base + size;
    let mut found = get(&HOOKED);
    for index in 0..count as usize {
        // SAFETY: a checked pointer array.
        let object = unsafe { objects.add(index).read_unaligned() };
        if object.is_null() {
            continue;
        }
        // SAFETY: the object starts with its table, which must be the title's.
        let table = unsafe { object.cast::<usize>().read_unaligned() };
        if !in_image(table, 16) {
            continue;
        }
        // SAFETY: the kind getter is the table's second method.
        let getter = unsafe { (table as *const usize).add(1).read_unaligned() };
        if !in_image(getter, 1) {
            continue;
        }
        // SAFETY: a method of this object's table, in the title's image.
        let kind = unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(*const std::ffi::c_void) -> i32>(getter)(object)
        };
        // SAFETY: the object has its target at +8 and its values from +0x10.
        let (target, values) = unsafe {
            (
                object.cast::<u8>().add(8).cast::<u32>().read_unaligned(),
                object.cast::<u8>().add(0x10).cast::<[u8; 16]>().read_unaligned(),
            )
        };
        note_target(kind, target);
        // Targets: 0 and 1 the motors (they reach the pad as rumble), 2 L2,
        // 3 R2, 4 the light bar.
        if target == 4 {
            let colour = match kind {
                1 => Some([values[0], values[1], values[2]]),
                2 => Some(LIGHTBAR_DEFAULT),
                _ => None,
            };
            if colour.is_some() {
                *LIGHTBAR.lock().unwrap_or_else(PoisonError::into_inner) = colour;
            }
            continue;
        }
        let slot = match target {
            2 => &mut found.left,
            3 => &mut found.right,
            _ => continue,
        };
        let Some(effect) = decode(kind, &values) else {
            continue;
        };
        // A release is no effect: the reader sends the pad its release.
        let bytes = encode(effect);
        *slot = if bytes[0] == 0x05 { [0; 11] } else { bytes };
    }
    *HOOKED.lock().unwrap_or_else(PoisonError::into_inner) = found;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_encodings() {
        assert_eq!(encode(Effect::Off), effect_off());
        // Weapon from 2 to 6 at full strength: the bytes tested on a pad.
        assert_eq!(
            encode(Effect::Weapon { start: 2, end: 6, strength: 8 }),
            [0x25, 0x44, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0]
        );
        let v = encode(Effect::Vibration { position: 4, amplitude: 8, frequency: 30 });
        let force: u32 = (4..10).map(|z| 7u32 << (3 * z)).sum();
        assert_eq!(v[..3], [0x26, 0xf0, 0x03]);
        assert_eq!(u32::from_le_bytes(v[3..7].try_into().unwrap()), force);
        assert_eq!(v[9], 30);
        let m = encode(Effect::MultiFeedback([0, 0, 0, 0, 0, 0, 2, 3, 2, 2]));
        assert_eq!(u16::from_le_bytes([m[1], m[2]]), 0b11_1100_0000);
        assert_eq!(encode(Effect::MultiFeedback([0; 10]))[0], 0x05);
        let s = encode(Effect::Slope { start: 0, end: 7, start_strength: 1, end_strength: 8 });
        assert_eq!(u16::from_le_bytes([s[1], s[2]]), 0x3ff);
    }

    #[test]
    fn title_kinds_decode() {
        let mut v = [0u8; 16];
        v[..3].copy_from_slice(&[2, 6, 8]);
        assert_eq!(decode(4, &v), Some(Effect::Weapon { start: 2, end: 6, strength: 8 }));
        assert_eq!(decode(2, &v), Some(Effect::Off));
        assert_eq!(decode(0, &v), None);
    }

    #[test]
    fn an_effect_on_one_trigger_leaves_the_other_to_its_level() {
        let weapon = encode(Effect::Weapon { start: 2, end: 6, strength: 8 });
        let level = vibration(0.5);
        let built = Triggers { left: [0; 11], right: weapon };
        let levels = Triggers { left: level, right: level };
        assert_eq!(per_trigger(built, levels), Triggers { left: level, right: weapon });
    }

    #[test]
    fn a_trigger_that_loses_its_effect_is_released() {
        let weapon = encode(Effect::Weapon { start: 2, end: 6, strength: 8 });
        let sent = Triggers { left: weapon, right: [0; 11] };
        let out = transition(sent, Triggers::default());
        assert_eq!(out, Triggers { left: effect_off(), right: [0; 11] });
        assert_eq!(vibration(0.05), [0; 11], "force 0 is no effect");
    }

    #[test]
    fn output_reports() {
        let t = Triggers { left: [0; 11], right: encode(Effect::Weapon { start: 2, end: 6, strength: 8 }) };
        // DualSense over USB: id 0x02, flags, motors at 3 and 4, R2 at 11.
        let r = output_report(Sony::DualSense, false, 48, (0xFF00, 0x8000), t, Some([1, 2, 3]));
        assert_eq!(r.len(), 48);
        assert_eq!(r[0], 0x02);
        assert_eq!(r[1], 0x03 | 0x04);
        assert_eq!((r[3], r[4]), (0x80, 0xFF));
        assert_eq!(r[11..22], t.right);
        assert_eq!(r[45..48], [1, 2, 3]);
        // Over Bluetooth: 0x31, CRC over 0xA2 and the first 74 bytes.
        let b = output_report(Sony::DualSense, true, 547, (0, 0), Triggers::default(), None);
        assert_eq!(b.len(), 547);
        assert_eq!(b[0], 0x31);
        let crc = crc32(&[&[0xA2], &b[..74]]);
        assert_eq!(b[74..78], crc.to_le_bytes());
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926, "CRC-32/IEEE check value");
    }
}
