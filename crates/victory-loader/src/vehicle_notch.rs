//! macOS port: the R2 throttle notch in vehicles, from the title's PS5 build,
//! while a PlayStation pad is read over HID (`VICTORY_DS_RUMBLE=1` with
//! `VICTORY_DUALSENSE=1` and `VICTORY_DS_TRIGGERS=1`, off by default). From
//! vodka-macos e64c6ae (`crates/larp-loader/src/vehicle_notch.rs`, GPL-3.0
//! like this crate).
//!
//! Both builds keep a per-frame vehicle trigger producer (Xbox `0x140d1b510`)
//! that drives the trigger-effect sources by name. On the PS5 the source
//! 1937662562 gives R2 the "notch" profile the chooser picks for cars: one
//! bump at 70% of the pull. The Xbox build has the same source and data but
//! its producer only turns the source off. This wraps the producer's call
//! and, after it, does what the PS5 does:
//!
//! - only for vehicle classes other than 8, with the producer's gate
//!   (`0x140d1bab0`) and the vehicle's component-12 byte +0x14d (no
//!   component counts as set). The PS5 also asks a user setting, which the
//!   Xbox build has no counterpart of; an open PlayStation pad stands for it;
//! - classes 9 to 11 take the profile as it is;
//! - otherwise the profile holds while the vehicle's component 17 has both
//!   words at +0x5d0/+0x5d8 set, recording the throttle each frame; without
//!   them it holds only while the throttle stays within 0.1 of the recorded
//!   value, and is dropped (the record reset to -1) once it moves further.
//!
//! The PS5 reads the throttle as the control value of the vehicle's
//! accelerate action; here it is the pad's right trigger after its dead zone
//! (pad +0x4c), the trigger the notch is felt on. The effect reaches the pad
//! through the title's own trigger effects (`gameinput_ds.rs`).

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

/// The producer's call in its caller `0x140d1ab40`, and the producer.
const CALL_SITE: usize = 0xd1_ab6a;
const PRODUCER: usize = 0xd1_b510;
/// The title functions the PS5 block calls, as the Xbox build has them.
const PLAYER_VEHICLE: usize = 0x4dd_7540;
const CONTROL_MODE: usize = 0x74_f3b0;
const PROFILE_CHOOSER: usize = 0xd1_bc90;
const PRODUCER_GATE: usize = 0xd1_bab0;
const SOURCE_FIND: usize = 0xd1_b0b0;
const SOURCE_GET: usize = 0xd1_b010;
const COMPONENT_12: usize = 0x4ec_2d10;
const COMPONENT_17: usize = 0x4e2_4670;

/// The notch source's name, and the type its object answers to.
const NOTCH_SOURCE: u32 = 1_937_662_562;
const SOURCE_TYPE: u32 = 3_185_043_843;

type Producer = extern "system" fn(usize, usize) -> u8;
type Lookup = extern "system" fn(u32) -> usize;
type Mode = extern "system" fn(usize) -> u32;
type Chooser = extern "system" fn(usize, *mut u32, *mut u32, u8) -> u64;
type Gate = extern "system" fn(u32, u64, u8) -> u8;
type Find = extern "system" fn(usize, *mut [u8; 4], u32) -> u64;
type Get = extern "system" fn(usize, *mut [usize; 2], *const [u8; 4]) -> u64;
type IsType = extern "system" fn(usize, u32) -> u8;
type SetKey = extern "system" fn(usize, u32);

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Whether a PlayStation pad is open. When false, [`producer`] leaves the
/// Xbox producer's output as it is.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The PS5's recorded throttle, as f32 bits; -1 at start.
static RECORDED: AtomicU32 = AtomicU32::new(0xbf80_0000);
/// The pad object (set by the trigger effect hook), for its right trigger.
static PAD: AtomicUsize = AtomicUsize::new(0);
/// The last decision logged, to log changes only.
static LAST: AtomicU32 = AtomicU32::new(u32::MAX);

/// Turns the notch on or off (a PlayStation pad came or went).
pub fn set_active(on: bool) {
    ACTIVE.store(on, Ordering::Relaxed);
}

/// Records the pad object the title hands its effect handler.
pub fn set_pad(pad: usize) {
    PAD.store(pad, Ordering::Relaxed);
}

/// What the PS5 block decides for one frame: whether the notch profile is
/// applied. `recorded` is its stored throttle.
fn decide(class: u8, gated: bool, geared: bool, throttle: f32, recorded: &mut f32) -> bool {
    if !gated {
        return false;
    }
    if (9..=11).contains(&class) {
        return true;
    }
    if geared {
        *recorded = throttle;
        return true;
    }
    // As compared there: off unless recorded+0.1 > throttle > recorded-0.1.
    if *recorded + 0.1 > throttle && throttle > *recorded - 0.1 {
        return true;
    }
    *recorded = -1.0;
    false
}

/// The right trigger, 0..1 after the pad's dead zone, or -1 (the PS5's value
/// when it cannot read the control) without a pad.
fn throttle() -> f32 {
    let pad = PAD.load(Ordering::Relaxed);
    if pad == 0 {
        return -1.0;
    }
    // SAFETY: the pad object the title passed its handler; it lives as long
    // as the pad, which outlives play. +0x48/+0x4c hold the triggers.
    let v = unsafe { ((pad + 0x4c) as *const f32).read_unaligned() };
    if v.is_finite() { v.clamp(-1.0, 1.0) } else { -1.0 }
}

fn at<T>(offset: usize) -> T {
    let addr = BASE.load(Ordering::Relaxed) + offset;
    // SAFETY: `T` is a function pointer type matching the title function at
    // `offset` (see the constants above).
    unsafe { std::mem::transmute_copy(&addr) }
}

extern "system" fn producer(owner: usize, player: usize) -> u8 {
    let original: Producer = at(PRODUCER);
    let result = original(owner, player);
    if ACTIVE.load(Ordering::Relaxed) {
        // SAFETY: called where the title calls its producer, with its arguments.
        unsafe { notch(owner, player) };
    }
    result
}

/// The PS5 block for source 1937662562, run after the Xbox producer.
///
/// # Safety
/// `owner` and `player` are what the title passes its vehicle producer.
unsafe fn notch(owner: usize, player: usize) {
    if owner == 0 || player == 0 {
        return;
    }
    // SAFETY: (whole block) the reads follow the producer's own; the calls
    // are the title functions it and the PS5 block call, on the title's
    // thread, with the arguments they are given there.
    unsafe {
        let player_id = *((player + 156) as *const u32);
        let holder = at::<Lookup>(PLAYER_VEHICLE)(player_id);
        if holder == 0 || *((holder + 16) as *const u8) & 0x20 == 0 {
            return;
        }
        let vehicle = *((holder + 2200) as *const usize);
        if vehicle == 0 {
            return;
        }
        let class = *((vehicle + 250) as *const u8);
        if class == 8 {
            return;
        }
        let vehicle_id = *((vehicle + 156) as *const u32);
        let mode = at::<Mode>(CONTROL_MODE)(player);
        let simple = (mode & !2) == 0 || mode == 3;
        let (mut key, mut other) = (0u32, 0u32);
        at::<Chooser>(PROFILE_CHOOSER)(vehicle, &mut key, &mut other, simple as u8);
        let gate = at::<Gate>(PRODUCER_GATE)(player_id, vehicle_id as u64, class) != 0;
        let flagged = match at::<Lookup>(COMPONENT_12)(vehicle_id) {
            0 => true,
            c => *((c + 0x14d) as *const u8) != 0,
        };
        let geared = match at::<Lookup>(COMPONENT_17)(vehicle_id) {
            0 => false,
            c => *((c + 0x5d0) as *const u16) != 0xffff && *((c + 0x5d8) as *const u16) != 0xffff,
        };
        let throttle = throttle();
        let mut recorded = f32::from_bits(RECORDED.load(Ordering::Relaxed));
        let apply = decide(class, gate && flagged, geared, throttle, &mut recorded);
        RECORDED.store(recorded.to_bits(), Ordering::Relaxed);

        let registry = owner + 704;
        let mut handle = [0u8; 4];
        at::<Find>(SOURCE_FIND)(registry, &mut handle, NOTCH_SOURCE);
        if handle[2] == 0 || u16::from_le_bytes([handle[0], handle[1]]) == 0 {
            return;
        }
        let key_handle = [handle[0], handle[1], handle[2], 0];
        let mut got = [0usize; 2];
        at::<Get>(SOURCE_GET)(registry, &mut got, &key_handle);
        let (refs, source) = (got[0], got[1]);
        if source == 0 {
            return;
        }
        let table = *(source as *const *const usize);
        let is_type: IsType = std::mem::transmute(*table);
        let busy = &*((owner + 744) as *const AtomicI32);
        if is_type(source, SOURCE_TYPE) != 0 {
            busy.fetch_add(1, Ordering::SeqCst);
            (*(refs as *const AtomicI32)).fetch_sub(1, Ordering::SeqCst);
            if apply {
                let set_key: SetKey = std::mem::transmute(*table.add(10));
                set_key(source, key);
            } else {
                *((source + 24) as *mut u8) = 0;
            }
            busy.fetch_sub(1, Ordering::SeqCst);
        } else {
            (*(refs as *const AtomicI32)).fetch_sub(1, Ordering::SeqCst);
        }

        let state = (class as u32)
            | (gate as u32) << 8
            | (flagged as u32) << 9
            | (geared as u32) << 10
            | (apply as u32) << 11
            | (key & 0xfff) << 12;
        if LAST.swap(state, Ordering::Relaxed) != state {
            tracing::debug!(class, gate, flagged, geared, throttle, recorded, apply, "R2 notch (PS5 vehicle block)");
        }
    }
}

/// The five bytes of `call PRODUCER` at `CALL_SITE`.
const EXPECTED_CALL: [u8; 5] = {
    let rel = (PRODUCER as isize - (CALL_SITE + 5) as isize) as i32;
    let b = rel.to_le_bytes();
    [0xE8, b[0], b[1], b[2], b[3]]
};

/// Makes the producer's call call [`producer`]: directly when in reach,
/// else through a relay (`jmp [rip+0]; <producer>`) in a page of ours near
/// the image. Series 1.0.2.1 only: the call's bytes are checked first.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize) -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    if CALL_SITE + 5 > size {
        return Err("the image is too small (another build?)".into());
    }
    let target = base + CALL_SITE;
    // SAFETY: inside the mapped image (checked above).
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != EXPECTED_CALL {
        return Err("the call is not the expected one (another build?)".into());
    }
    let hook = producer as *const () as usize;
    let aim = |to: usize| i32::try_from(to as i64 - (target + 5) as i64).ok();
    let rel = match aim(hook) {
        Some(rel) => rel,
        None => {
            let page = crate::tls::near_image(base, size, 4096).map_err(|e| e.to_string())? as usize;
            let mut relay = vec![0xFF, 0x25, 0, 0, 0, 0];
            relay.extend_from_slice(&(hook as u64).to_le_bytes());
            // SAFETY: our fresh page, made executable once written.
            unsafe {
                std::ptr::copy_nonoverlapping(relay.as_ptr(), page as *mut u8, relay.len());
                let mut old = 0;
                VirtualProtect(page as *const _, 4096, PAGE_EXECUTE_READ, &mut old);
                FlushInstructionCache(GetCurrentProcess(), page as *const _, relay.len());
            }
            aim(page).ok_or("the relay page is out of reach")?
        }
    };
    BASE.store(base, Ordering::Relaxed);
    let mut call = [0xE8u8; 5];
    call[1..].copy_from_slice(&rel.to_le_bytes());
    // SAFETY: the call's five bytes, checked above, made writable for the
    // write and given their protection back; nothing runs yet.
    unsafe {
        let mut old = 0;
        if VirtualProtect(target as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err("the call would not become writable".into());
        }
        std::ptr::copy_nonoverlapping(call.as_ptr(), target as *mut u8, 5);
        VirtualProtect(target as *const _, 5, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, 5);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        let mut r = -1.0;
        // Gate off: nothing applied, record kept.
        assert!(!decide(0, false, true, 0.5, &mut r));
        assert_eq!(r, -1.0);
        // Classes 9..11 take the profile as it is.
        assert!(decide(10, true, false, 0.9, &mut r));
        assert_eq!(r, -1.0);
        // Geared: applied, throttle recorded.
        assert!(decide(0, true, true, 0.4, &mut r));
        assert_eq!(r, 0.4);
        // Not geared: holds within 0.1 of the record...
        assert!(decide(0, true, false, 0.45, &mut r));
        assert!(decide(0, true, false, 0.35, &mut r));
        // ...and drops (record reset) once further.
        assert!(!decide(0, true, false, 0.55, &mut r));
        assert_eq!(r, -1.0);
        assert!(!decide(0, true, false, 0.0, &mut r));
        // At rest with a reset record: -1 is within reach only of -1.
        assert!(decide(0, true, false, -1.0, &mut r));
    }

    #[test]
    fn expected_call_targets_producer() {
        assert_eq!(EXPECTED_CALL[0], 0xE8);
        let rel = i32::from_le_bytes(EXPECTED_CALL[1..5].try_into().unwrap());
        assert_eq!((CALL_SITE + 5).wrapping_add_signed(rel as isize), PRODUCER);
    }
}
