//! Offline camera support for the macOS F7 Cockpit build.
//!
//! Port of the native selector design in mathiash98/vodka-macos
//! (crates/larp-game/src/hooks.rs, crates/larp-hle/src/firstperson.rs,
//! apps/larp/src/hooks.rs and camera_x64.s), GPL-3.0-or-later. Cross-checked
//! against sahib453/WinMac 60f9694c, winmac-game and winmac-hle. See NOTICE.
//! Adapted for SebMac on 2026-12-27 with owner-scoped restoration, opt-in
//! via the Race panel, an exact image gate, and no settings-file dependency.
//!
//! F7 sends one bit. Only the title's own selector thread, at the point it
//! chooses a view, can use the live view object. No game pointer crosses into
//! the input or Metal layer. The selector remains responsible for placement,
//! steering, look, visibility, and the transition into and out of the car.
#![cfg_attr(not(all(windows, target_arch = "x86_64")), allow(dead_code))]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const CAMERA_SELECT: usize = 0x8317a0;
const LIVE_VIEW_STATE: usize = 0x5073c20;
const MODE: usize = 0x98;
const ENTRY_BYTES: usize = 7;
const ENTRY_DIGEST: &str = "784017362c961645f282c159e5ca7b2656bce3f857e793ed22d4cb0186bc87b9";
const FIRST_PERSON: u32 = 2;

static INSTALLED: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(false);
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// A capability, not an operating-system or title-version guess.
pub fn available() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

/// Called when the choice changes, including when the menu has to give it up.
pub fn request(want: bool) {
    WANTED.store(want && available(), Ordering::Release);
}

/// Moves whenever the title's own selector is handed the first-person view
/// asked for here. The request alone proves nothing: during a load or a scene
/// the selector may not come round, or may have no live view to change.
pub fn taken() -> u32 {
    TAKEN.load(Ordering::Acquire)
}

fn supported(
    build: &str,
    size: usize,
    sections: &[victory_pe::SectionInfo],
) -> Result<(), &'static str> {
    if build != BUILD {
        return Err("unsupported game build");
    }
    let code = |rva: usize, n: usize| {
        let Some(end) = rva.checked_add(n) else {
            return false;
        };
        end <= size
            && sections.iter().any(|s| {
                let start = s.rva as usize;
                s.characteristics & 0x6000_0000 == 0x6000_0000
                    && start <= rva
                    && end - start <= s.file_size.min(s.virtual_size) as usize
            })
    };
    if !code(CAMERA_SELECT, ENTRY_BYTES) || !code(LIVE_VIEW_STATE, 1) {
        return Err("camera routines outside executable image");
    }
    Ok(())
}

/// An identity token only. The saved address is never dereferenced. On each
/// visit the title supplies its current object afresh on the camera thread.
#[derive(Debug, Default)]
struct View {
    saved: Option<(usize, u32)>,
}

impl View {
    fn choose(&mut self, owner: usize, mode: u32, enable: bool) -> Option<u32> {
        if owner == 0 || mode > FIRST_PERSON {
            self.saved = None;
            return None;
        }
        if self.saved.is_some_and(|(who, _)| who != owner) {
            self.saved = None;
        }
        if !enable {
            let (_, previous) = self.saved.take()?;
            // If the game has already left first person, keep its decision.
            return (mode == FIRST_PERSON).then_some(previous);
        }
        if mode == FIRST_PERSON {
            // In particular never claim a phone view the game already owned.
            return None;
        }
        // Remember the most recent ordinary camera the title requested.
        self.saved = Some((owner, mode));
        Some(FIRST_PERSON)
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub use windows::install;

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use super::*;
    use std::sync::{Mutex, atomic::AtomicUsize};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READWRITE, PAGE_WRITECOPY,
        VirtualQuery,
    };

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
    static GET_STATE: AtomicUsize = AtomicUsize::new(0);
    static RESTORE: AtomicBool = AtomicBool::new(false);
    static TRACE: AtomicBool = AtomicBool::new(false);
    static TRACK: Mutex<Track> = Mutex::new(Track {
        view: View { saved: None },
        calls: 0,
        changes: 0,
        present: 0,
        rejected: 0,
    });

    struct Track {
        view: View,
        calls: u64,
        changes: u64,
        present: u64,
        rejected: u64,
    }

    /// Verify ordinary writable storage before touching a live field. No
    /// change of protection and no polling or searching for an object.
    fn live_mode(owner: usize) -> Option<*mut u32> {
        if owner < 65536 || owner % 4 != 0 {
            return None;
        }
        let address = owner.checked_add(MODE)?;
        let end = address.checked_add(size_of::<u32>())?;
        // SAFETY: the result struct is plain integers and pointers.
        let mut region: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: local query only, valid buffer, no dereference by us.
        if unsafe { VirtualQuery(address as _, &mut region, n) } != n
            || region.State != MEM_COMMIT
            || region.Protect & PAGE_GUARD != 0
            || !matches!(region.Protect & 255, PAGE_READWRITE | PAGE_WRITECOPY)
            || (region.BaseAddress as usize).checked_add(region.RegionSize)? < end
        {
            return None;
        }
        Some(address as *mut u32)
    }

    extern "system" fn camera_tick() {
        let want = WANTED.load(Ordering::Acquire);
        if !want && !RESTORE.load(Ordering::Acquire) {
            return;
        }
        // Never block the selector, including on possible re-entry.
        let Ok(mut t) = TRACK.try_lock() else { return };
        let get = GET_STATE.load(Ordering::Acquire);
        if get == 0 {
            return;
        }
        // SAFETY: install validates the full build, mapped routine and
        // selector identity. This is the title's no-argument live view
        // accessor on the selector thread, as in the upstream ports.
        let owner = unsafe { std::mem::transmute::<usize, extern "system" fn() -> usize>(get) }();
        let Some(field) = live_mode(owner) else {
            t.rejected = t.rejected.saturating_add(1);
            if TRACE.load(Ordering::Relaxed) && (t.rejected == 1 || t.rejected % 300 == 0) {
                tracing::info!(skipped = t.rejected, "cockpit: waiting for a live view");
            }
            return;
        };
        // SAFETY: only the live four-byte field of this verified title's
        // active object is accessed, during its own camera selection.
        let before = unsafe { field.read_unaligned() };
        t.calls = t.calls.saturating_add(1);
        if before == FIRST_PERSON {
            t.present = t.present.saturating_add(1);
        }
        let desired = t.view.choose(owner, before, want);
        if let Some(mode) = desired {
            // SAFETY: still in the same callback, same verified owner and
            // field. Only a known view or its own saved value is permitted.
            unsafe { field.write_unaligned(mode) };
            t.changes = t.changes.saturating_add(1);
        }
        // A first-person view already owned by the title (e.g. the phone)
        // is not confirmation of the pending cockpit request.
        if want && t.view.saved.is_some() && (before == FIRST_PERSON || desired == Some(FIRST_PERSON)) {
            TAKEN.fetch_add(1, Ordering::Release);
        }
        RESTORE.store(t.view.saved.is_some(), Ordering::Release);
        if TRACE.load(Ordering::Relaxed)
            && (!want
                || t.calls == 1
                || t.calls % 120 == 0
                || (desired.is_some() && t.changes <= 4))
        {
            // SAFETY: as above. Read back here, never from the input thread.
            let after = unsafe { field.read_unaligned() };
            tracing::info!(
                wanted = want,
                before,
                after,
                selections = t.calls,
                changed = t.changes,
                already_first = t.present,
                skipped = t.rejected,
                "cockpit: native selection"
            );
        }
    }

    // x64 Windows calling convention. The selector's own signature is
    // opaque. Preserve its volatile arguments and flags, give camera_tick
    // 32 bytes of shadow space and a 16-byte aligned stack, then tail-call
    // the unmodified selector with its original return address.
    #[unsafe(naked)]
    extern "system" fn select_view() {
        core::arch::naked_asm!(
            "pushfq",
            "push rax", "push rcx", "push rdx", "push r8", "push r9", "push r10", "push r11",
            "sub rsp, 136",
            "movaps [rsp+32], xmm0", "movaps [rsp+48], xmm1", "movaps [rsp+64], xmm2",
            "movaps [rsp+80], xmm3", "movaps [rsp+96], xmm4", "movaps [rsp+112], xmm5",
            "call {tick}",
            "movaps xmm5, [rsp+112]", "movaps xmm4, [rsp+96]", "movaps xmm3, [rsp+80]",
            "movaps xmm2, [rsp+64]", "movaps xmm1, [rsp+48]", "movaps xmm0, [rsp+32]",
            "add rsp, 136",
            "pop r11", "pop r10", "pop r9", "pop r8", "pop rdx", "pop rcx", "pop rax",
            "popfq",
            "jmp qword ptr [rip + {original}]",
            tick = sym camera_tick, original = sym ORIGINAL,
        )
    }

    /// Register once inside SebMac's own loader, before starting the title.
    ///
    /// # Safety
    /// `image` must be the main module matching `build`, mapped for this
    /// process's entire execution and still idle. Call only at startup.
    pub unsafe fn install(image: &crate::LoadedImage, build: &str) -> Result<(), String> {
        let info = image.info();
        supported(build, info.size_of_image as usize, &info.sections)?;
        if INSTALLED.load(Ordering::Acquire) || GET_STATE.load(Ordering::Acquire) != 0 {
            return Err("camera already registered".into());
        }
        let base = image.base();
        let get = base
            .checked_add(LIVE_VIEW_STATE)
            .ok_or("invalid accessor")?;
        let selector = base.checked_add(CAMERA_SELECT).ok_or("invalid selector")?;
        // Read just the published short identity from this process's own
        // mapping. Keep a copy so the comparison never aliases the update.
        let mut original = [0u8; ENTRY_BYTES];
        // SAFETY: supported() required an in-range, readable code section.
        original.copy_from_slice(unsafe {
            std::slice::from_raw_parts(selector as *const u8, ENTRY_BYTES)
        });
        if blake3::hash(&original).to_hex().as_str() != ENTRY_DIGEST {
            return Err("camera signature mismatch".into());
        }
        GET_STATE.store(get, Ordering::Release);
        TRACE.store(
            std::env::var("VICTORY_COCKPIT_TRACE").as_deref() == Ok("1"),
            Ordering::Relaxed,
        );
        // SAFETY: idle module with the exact supported identity, verified
        // executable ranges, and the upstream whole-instruction signature.
        // The built-in loader compares this signature before registering.
        if let Err(e) = unsafe {
            crate::detour::detour(
                selector,
                &original,
                &[],
                select_view as *const () as usize,
                &ORIGINAL,
            )
        } {
            GET_STATE.store(0, Ordering::Release);
            return Err(e.to_string());
        }
        INSTALLED.store(true, Ordering::Release);
        Ok(())
    }

    #[cfg(test)]
    mod windows_tests {
        use super::*;
        static MOCK: AtomicUsize = AtomicUsize::new(0);
        static OBSERVED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn current() -> usize {
            MOCK.load(Ordering::Relaxed)
        }
        type Camera = extern "system" fn(u64, f64, u64, f64, u64, f64) -> f64;
        extern "system" fn original(a: u64, b: f64, c: u64, d: f64, e: u64, f: f64) -> f64 {
            let mode = live_mode(current()).map_or(99, |ptr| {
                // SAFETY: this test only passes local, live and aligned mock storage.
                unsafe { ptr.read_unaligned() as usize }
            });
            OBSERVED.store(mode, Ordering::Relaxed);
            a as f64 + 2.0 * b + c as f64 * 4.0 + d * 8.0 + e as f64 * 16.0 + f * 32.0
        }

        #[test]
        fn abi_preserves_integer_float_stack_arguments_and_return_and_selects_before_original() {
            let mut field = vec![0x1234_5678u32; MODE / 4 + 4];
            let idx = MODE / 4;
            field[idx] = 1;
            assert!(!available());
            request(true);
            assert!(!WANTED.load(Ordering::Acquire));
            GET_STATE.store(current as *const () as usize, Ordering::Release);
            ORIGINAL.store(original as *const () as usize, Ordering::Release);
            MOCK.store(field.as_mut_ptr() as usize, Ordering::Relaxed);
            INSTALLED.store(true, Ordering::Release);
            // SAFETY: exact Windows x64 signature of the test's tail target.
            let call: Camera = unsafe { std::mem::transmute(select_view as *const ()) };
            let check = |wanted| {
                let result = call(41, 3.5, 42, 7.25, 43, 1.125);
                assert_eq!(result, 41.0 + 7.0 + 168.0 + 58.0 + 688.0 + 36.0);
                assert_eq!(OBSERVED.load(Ordering::Relaxed), wanted);
            };
            // Only a selection that got the view counts as taken up.
            let seen = taken();
            check(1);
            request(true);
            assert_eq!(taken(), seen);
            check(2);
            assert_eq!(taken(), seen + 1);
            for _ in 0..300 {
                check(2);
            }
            assert_eq!(taken(), seen + 301);
            request(false);
            check(1);
            check(1);
            assert_eq!(taken(), seen + 301);
            request(true);
            check(2);
            let good = MOCK.swap(0, Ordering::Relaxed);
            check(99);
            assert_eq!(taken(), seen + 302);
            request(false);
            check(99);
            MOCK.store(good, Ordering::Relaxed);
            check(1);
            assert!(
                field
                    .iter()
                    .enumerate()
                    .all(|(i, &x)| x == if i == idx { 1 } else { 0x1234_5678 })
            );
            // A phone view is neither ours to restore nor evidence that
            // the camera has taken up a new cockpit request.
            let after = taken();
            field[idx] = FIRST_PERSON;
            request(true);
            check(FIRST_PERSON as usize);
            check(FIRST_PERSON as usize);
            assert_eq!(taken(), after);
            assert!(!RESTORE.load(Ordering::Acquire));
            request(false);
            check(FIRST_PERSON as usize);
            request(true);
            field[idx] = 0;
            check(FIRST_PERSON as usize);
            assert_eq!(taken(), after + 1);
            request(false);
            check(0);
            assert!(!RESTORE.load(Ordering::Acquire));
            MOCK.store(0, Ordering::Relaxed);
            INSTALLED.store(false, Ordering::Release);
            GET_STATE.store(0, Ordering::Release);
            ORIGINAL.store(0, Ordering::Release);
        }

        #[test]
        fn invalid_or_misaligned_addresses_are_rejected_before_read() {
            for invalid in [0, 1, 65535, 65537, usize::MAX, usize::MAX - 3] {
                assert_eq!(live_mode(invalid), None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> victory_pe::SectionInfo {
        victory_pe::SectionInfo {
            name: "synthetic".into(),
            characteristics: 0x6000_0000,
            file_offset: 0,
            file_size: 0x1000_0000,
            rva: 0,
            virtual_size: 0x1000_0000,
        }
    }

    #[test]
    fn exact_identity_and_both_code_ranges_required() {
        assert!(supported(BUILD, usize::MAX, &[image()]).is_ok());
        for bad in [
            "",
            &BUILD[..16],
            &format!("{BUILD}1"),
            &format!("{}x", &BUILD[..63]),
        ] {
            assert!(supported(bad, usize::MAX, &[image()]).is_err());
        }
        for size in [CAMERA_SELECT + ENTRY_BYTES - 1, LIVE_VIEW_STATE] {
            assert!(supported(BUILD, size, &[image()]).is_err());
        }
        let mut section = image();
        section.characteristics = 0x4000_0000;
        assert!(supported(BUILD, usize::MAX, &[section]).is_err());
        let mut section = image();
        section.virtual_size = LIVE_VIEW_STATE.min(CAMERA_SELECT) as u32;
        assert!(supported(BUILD, usize::MAX, &[section]).is_err());
        assert!(supported(BUILD, usize::MAX, &[]).is_err());
    }

    #[test]
    fn relinquish_only_a_camera_we_acquired() {
        for initial in [0, 1] {
            let mut view = View::default();
            assert_eq!(view.choose(1, initial, false), None);
            assert_eq!(view.choose(1, initial, true), Some(FIRST_PERSON));
            for _ in 0..10000 {
                assert_eq!(view.choose(1, FIRST_PERSON, true), None);
            }
            assert_eq!(view.choose(1, FIRST_PERSON, false), Some(initial));
            assert_eq!(view.choose(1, FIRST_PERSON, false), None);
        }
        let mut v = View::default();
        assert_eq!(v.choose(1, FIRST_PERSON, true), None);
        assert_eq!(v.choose(1, FIRST_PERSON, false), None);
    }

    #[test]
    fn phone_cut_and_vehicle_change_do_not_inherit_an_unrelated_view() {
        let mut v = View::default();
        assert_eq!(v.choose(1, 0, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(2, FIRST_PERSON, false), None);
        assert_eq!(v.choose(2, 1, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(3, 0, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(3, FIRST_PERSON, false), Some(0));
        assert_eq!(v.choose(3, 1, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(3, 0, false), None);
        assert_eq!(v.choose(3, FIRST_PERSON, false), None);
        assert_eq!(v.choose(3, 1, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(3, 0, true), Some(FIRST_PERSON));
        assert_eq!(v.choose(3, FIRST_PERSON, false), Some(0));
    }

    #[test]
    fn never_assume_an_unknown_view_is_an_ordinary_camera() {
        for mode in [3, 4, 255, u32::MAX] {
            let mut v = View::default();
            assert_eq!(v.choose(0, 0, true), None);
            assert_eq!(v.choose(77, 0, true), Some(2));
            assert_eq!(v.choose(77, mode, true), None);
            assert_eq!(v.choose(77, 2, false), None);
            assert_eq!(v.choose(77, mode, false), None);
        }
    }
}
