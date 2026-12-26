//! The race in the title's 16-bit range allocator, fixed
//! (`VICTORY_RANGE_ALLOCATOR_FIX=1`; off unless asked).
//!
//! The allocator's slot ensure reads a slot's sizes, calls its free and
//! alloc helpers (each of which takes the allocator's lock for itself) and
//! ends in a tail call, with nothing held across the whole: two workers can
//! both pass the size test on one slot and overwrite a live node. The free
//! lists then take a cycle (a walker spins for good) or a link becomes -1,
//! and the free-node check takes -1 for a free node's head, so the merge
//! scales it by the node's 20 bytes and writes far outside the array. Two
//! fixes: the slot ensure runs whole under the allocator's own lock (it is
//! recursive: it counts its owner's re-entries, so the helpers' own lock and
//! unlock nest), through a detour that keeps the function as it was
//! callable ([`crate::detour::detour`]); and the free-node check's `je`
//! becomes `jbe`, one byte, same target, so -1 (above the heads) is not
//! taken for one.
//!
//! From the fork of the same base (larp d3ef0dae, GPL-3.0-or-later:
//! `apps/larp/src/hooks.rs` `range_allocator`, `slot_ensure_locked`, the
//! offsets in `crates/larp-game/src/hooks.rs` `RangeAllocator`), there
//! ported from Victory-xmem `crates/victory-loader/src/range_allocator.rs`
//! (upstream PR #466, by vMohammad24, GPL-3.0-or-later). Here: only for the
//! build the offsets are for (by its BLAKE3), and only if every byte this
//! relies on is the expected one in the mapped image ([`CHECKS`]: the two
//! sites, the lock's and unlock's entries, and a helper's own lock of the
//! object), before anything is written; otherwise nothing is written and
//! the start-up line says which.
//!
//! One start-up line says what was done. Only offsets, lengths and
//! fingerprints of the build are stored here (docs/asset-policy.md).

#[cfg(windows)]
use std::sync::atomic::{AtomicUsize, Ordering};

/// The switch: `1` puts the fixes in; unset or anything else leaves the
/// title as it is and says nothing.
pub const SWITCH: &str = "VICTORY_RANGE_ALLOCATOR_FIX";

/// Full BLAKE3 digest of the compatible executable.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Function and data offsets. The loader obtains the displaced instructions
/// only from the verified local mapping, before any title thread can run.
const SLOT_ENSURE: u32 = 0x00BC_0380;
const LOCK_OBJECT: u32 = 0x076B_8E70;
const LOCK: u32 = 0x0000_4B40;
const UNLOCK: u32 = 0x04D9_DAB0;
const FREE_NODE: u32 = 0x00AD_52DB;
const HELPER_LOCKS: u32 = 0x00BC_04D8;

type Window = (u32, usize, &'static str, &'static str);
#[rustfmt::skip]
const CHECKS: [Window; 5] = [
    (SLOT_ENSURE, 15, "07b3fae6c1d1124418e73bb21f3f6f6fbeaeb6ed00cf43d48b3d6e4243341b77", "the slot ensure's entry"),
    (FREE_NODE, 9, "9c6c3b72664ed16a8f275920bb29e8c3865bc4b662d9f2144199b5060b4a4ed0", "the free-node check"),
    (LOCK, 12, "ba7190b61460fb2339d8d8a25bd39f4327ee9373ffd743c3278b730a3252ea6a", "the lock's entry"),
    (UNLOCK, 8, "70282b21f8b5b4ac0df3d7894e153765aa5a166073733550c979dfbcffd7f79c", "the unlock's entry"),
    (HELPER_LOCKS, 12, "34ce70c5f83ebeb72f8a26d56b88b31c891dc10bb960a57c1c0da6dcb7c966f4", "a helper's lock of the allocator's object"),
];

/// Whether to put the fixes in, from everything but the image's bytes.
/// `None`: not asked for, so nothing is done or said. `Some(Err(why))`:
/// asked for, and the title stays as it is. `switch_value` is the value of
/// [`SWITCH`] and `build` the BLAKE3 (hex) of the original executable.
pub fn wanted(switch_value: Option<&str>, build: &str) -> Option<Result<(), String>> {
    if switch_value.map(str::trim) != Some("1") {
        return None;
    }
    let known = build.eq_ignore_ascii_case(BUILD);
    Some(if known {
        Ok(())
    } else {
        Err("not the build it was written for (another executable)".into())
    })
}

/// Validate all the locations before either edit. Copy the two small
/// windows so that later writes cannot alias any of the borrowed bytes.
fn verified<'a>(
    checks: &[Window; 5],
    size: u32,
    at: impl Fn(u32, usize) -> &'a [u8],
) -> Result<([u8; 15], [u8; 9]), String> {
    let mut entry = [0; 15];
    let mut guard = [0; 9];
    for &(rva, len, digest, what) in checks {
        if rva > size || len > (size - rva) as usize {
            return Err("not the build it was written for (the image is too small)".into());
        }
        let bytes = at(rva, len);
        if bytes.len() != len || blake3::hash(bytes).to_hex().as_str() != digest {
            return Err(format!(
                "the bytes at +{rva:#x} ({what}) are not the expected ones; nothing written"
            ));
        }
        if rva == SLOT_ENSURE {
            entry.copy_from_slice(bytes);
        } else if rva == FREE_NODE {
            guard.copy_from_slice(bytes);
        }
    }
    Ok((entry, guard))
}

fn reject_invalid_link(mut guard: [u8; 9]) -> [u8; 9] {
    // The verified short branch must also reject an out-of-range link.
    guard[7] = 0x76;
    guard
}

/// The start-up line's text, after the `range alloc` label.
fn line(done: &Result<(), String>) -> String {
    match done {
        Ok(()) => format!(
            "fixed: the slot ensure at +{SLOT_ENSURE:#x} runs under the allocator's lock, the free-node check at +{FREE_NODE:#x} rejects the -1 link ({SWITCH}=1)"
        ),
        Err(why) => format!("left as it was, its race stays ({SWITCH}=1): {why}"),
    }
}

#[cfg(windows)]
type LockFn = unsafe extern "system" fn(usize);
#[cfg(windows)]
type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;

/// The lock object, the lock and the unlock in the mapped image, and the
/// slot ensure as it was (the detour's copy); stored before the detour is
/// placed and never changed (but by the tests).
#[cfg(windows)]
static OBJECT_AT: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static LOCK_AT: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static UNLOCK_AT: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// In place of the slot ensure: the function as it was, whole, under the
/// allocator's lock.
#[cfg(windows)]
unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    // SAFETY: stored before the detour is placed (`at_start`, or a test's own).
    let (lock, unlock, original) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(LOCK_AT.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(UNLOCK_AT.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, SlotEnsureFn>(ORIGINAL.load(Ordering::Acquire)),
        )
    };
    let object = OBJECT_AT.load(Ordering::Relaxed);
    // SAFETY: the allocator's own object and entry points, and the function
    // as it was with its own arguments.
    unsafe {
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

/// Puts the fixes in the image of `size` bytes mapped at `base` if
/// [`wanted`] says so and every byte of [`CHECKS`] is the expected one.
/// Before any title thread runs. Returns what to print at start-up; `None`
/// when not asked for.
#[cfg(windows)]
pub fn at_start(switch_value: Option<&str>, build: &str, base: u64, size: u32) -> Option<String> {
    let done = wanted(switch_value, build)?.and_then(|()| {
        // SAFETY: inside the mapped image (`verified` checks the size first).
        let (entry, guard) = verified(&CHECKS, size, |rva, len| unsafe { std::slice::from_raw_parts((base + u64::from(rva)) as *const u8, len) })?;
        let base = base as usize;
        OBJECT_AT.store(base + LOCK_OBJECT as usize, Ordering::Relaxed);
        LOCK_AT.store(base + LOCK as usize, Ordering::Relaxed);
        UNLOCK_AT.store(base + UNLOCK as usize, Ordering::Relaxed);
        // SAFETY: the bytes are this build's, checked above: whole
        // instructions no branch targets, without relative operands; no
        // title code runs yet; the hook has the function's signature.
        unsafe {
            crate::detour::detour(
                base + SLOT_ENSURE as usize,
                &entry,
                &[],
                slot_ensure_locked as *const () as usize,
                &ORIGINAL,
            )
        }
        .map_err(|e| format!("the slot ensure not wrapped: {e}; nothing written"))?;
        if crate::patch_code(base as u64, FREE_NODE, &guard, &reject_invalid_link(guard)) {
            Ok(())
        } else {
            Err(format!(
                "the slot ensure runs under the lock, but the free-node check at +{FREE_NODE:#x} could not be written (it still takes -1)"
            ))
        }
    });
    Some(line(&done))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_full_known_build_and_opt_in_are_accepted() {
        for value in [None, Some(""), Some("0"), Some("on"), Some("2")] {
            assert_eq!(wanted(value, BUILD), None);
        }
        assert_eq!(wanted(Some(" 1 "), &BUILD.to_uppercase()), Some(Ok(())));
        let changed = format!("{}0", &BUILD[..63]);
        for build in ["", &BUILD[..16], &BUILD[..63], &changed] {
            assert!(wanted(Some("1"), build).unwrap().is_err());
        }
    }

    #[test]
    fn a_short_mapping_or_any_changed_window_aborts_before_installation() {
        // Synthetic input, including the local copy used by the detour.
        let fixtures: [Vec<u8>; 5] = std::array::from_fn(|i| vec![i as u8 + 1; CHECKS[i].1]);
        let mut checks = CHECKS;
        for (check, data) in checks.iter_mut().zip(&fixtures) {
            check.2 = Box::leak(blake3::hash(data).to_hex().to_string().into_boxed_str());
        }
        let read = |rva, _| fixtures[checks.iter().position(|c| c.0 == rva).unwrap()].as_slice();
        let (entry, guard) = verified(&checks, u32::MAX, read).unwrap();
        assert_eq!(entry, [1; 15]);
        assert_eq!(guard, [2; 9]);
        let corrected = reject_invalid_link(guard);
        assert_eq!(corrected[7], 0x76);
        assert_eq!(
            guard.iter().zip(corrected).filter(|(a, b)| *a != b).count(),
            1
        );
        assert!(
            verified(&checks, UNLOCK, read)
                .unwrap_err()
                .contains("too small")
        );
        for (i, &(rva, len, _, what)) in checks.iter().enumerate() {
            for byte in 0..len {
                let mut wrong = fixtures[i].clone();
                wrong[byte] ^= 1;
                let reason = verified(&checks, u32::MAX, |at, n| {
                    if at == rva { &wrong } else { read(at, n) }
                })
                .unwrap_err();
                assert!(reason.contains(what) && reason.contains("nothing written"));
            }
        }
    }

    #[cfg(windows)]
    mod locked {
        use super::super::{LOCK_AT, OBJECT_AT, ORIGINAL, UNLOCK_AT, slot_ensure_locked};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        static HELD: AtomicBool = AtomicBool::new(false);
        static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
        static UNLOCKS: AtomicUsize = AtomicUsize::new(0);
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        static OVERLAPS: AtomicUsize = AtomicUsize::new(0);
        static UNHELD: AtomicBool = AtomicBool::new(false);
        static CONTENDED: AtomicBool = AtomicBool::new(false);
        static ENTERED: AtomicBool = AtomicBool::new(false);
        static SLOT: AtomicUsize = AtomicUsize::new(0);
        static OBJECT_SEEN: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn lock(object: usize) {
            OBJECT_SEEN.store(object, Ordering::Relaxed);
            ATTEMPTS.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while HELD
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                assert!(Instant::now() < deadline, "the lock was never given back");
                std::thread::yield_now();
            }
        }

        unsafe extern "system" fn unlock(_: usize) {
            UNLOCKS.fetch_add(1, Ordering::SeqCst);
            HELD.store(false, Ordering::Release);
        }

        /// The slot ensure as it was: a read and a write of the slot's size
        /// with a wait between, the window of the title's race.
        unsafe extern "system" fn slot_ensure(_: usize, size: u32, slot: usize) -> usize {
            UNHELD.fetch_or(!HELD.load(Ordering::Acquire), Ordering::Relaxed);
            if INSIDE.fetch_add(1, Ordering::SeqCst) != 0 {
                OVERLAPS.fetch_add(1, Ordering::SeqCst);
            }
            ENTERED.store(true, Ordering::Release);
            let old = SLOT.load(Ordering::Relaxed);
            // The first stays until the second worker is at the lock.
            let deadline = Instant::now() + Duration::from_secs(2);
            while old == 0 && ATTEMPTS.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
                std::thread::yield_now();
            }
            CONTENDED.fetch_or(
                old == 0 && ATTEMPTS.load(Ordering::SeqCst) >= 2,
                Ordering::Relaxed,
            );
            SLOT.store(old + size as usize, Ordering::Relaxed);
            INSIDE.fetch_sub(1, Ordering::SeqCst);
            slot
        }

        /// Two workers on one slot: the second waits at the lock while the
        /// first is inside, so neither's write is lost and each returns
        /// what the function did.
        #[test]
        fn two_workers_on_one_slot_go_in_one_at_a_time() {
            ORIGINAL.store(slot_ensure as *const () as usize, Ordering::Release);
            LOCK_AT.store(lock as *const () as usize, Ordering::Relaxed);
            UNLOCK_AT.store(unlock as *const () as usize, Ordering::Relaxed);
            OBJECT_AT.store(0x76B_8E70, Ordering::Relaxed);
            let (first, second) = std::thread::scope(|scope| {
                // SAFETY: the stand-ins above, stored first.
                let first = scope.spawn(|| unsafe { slot_ensure_locked(1, 3, 7) });
                let deadline = Instant::now() + Duration::from_secs(2);
                while !ENTERED.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                // SAFETY: as above.
                let second = scope.spawn(|| unsafe { slot_ensure_locked(1, 4, 8) });
                (first.join().unwrap(), second.join().unwrap())
            });
            assert_eq!((first, second), (7, 8));
            assert_eq!(
                (
                    ATTEMPTS.load(Ordering::SeqCst),
                    UNLOCKS.load(Ordering::SeqCst)
                ),
                (2, 2)
            );
            assert!(
                CONTENDED.load(Ordering::Relaxed),
                "the second came to the lock while the first was inside"
            );
            assert!(!UNHELD.load(Ordering::Relaxed) && OVERLAPS.load(Ordering::SeqCst) == 0);
            assert_eq!(SLOT.load(Ordering::Relaxed), 7, "both sizes, none lost");
            assert_eq!(OBJECT_SEEN.load(Ordering::Relaxed), 0x76B_8E70);
            assert!(!HELD.load(Ordering::Acquire));
        }
    }
}
