//! macOS port: the darker vignette when aiming or moving fast left out
//! (`VICTORY_POSTFX_AIM_VIGNETTE=0`; unset or anything else, the title's).
//!
//! title+0x496970 applies the exposure spot meter's modifiers by the
//! camera's state: `SPOTMETER_aiming` when aiming and `SPOTMETER_fast` (or
//! `_vignettefix`) when moving fast. Each brings a black vignette and moves
//! the spot the exposure is metered on. With the switch both blocks are
//! skipped: the `jne rel8` ahead of each becomes a `jmp rel8` with the same
//! displacement. Before any title thread runs, and only if this holds:
//!
//! * the executable is the build the offsets are for, by its BLAKE3;
//! * both guards hold the bytes expected (checked on our 1.0.2.1
//!   executable, 2026-12-13). If either differs, neither is written.
//!
//! One start-up line says what was done. Only offsets and short byte
//! patterns of the build are stored here (docs/asset-policy.md).
//!
//! Ported from vodka-macos e64c6ae (mathiash98/vodka-macos, GPL-3.0:
//! `apps/larp/src/hooks.rs` `aim_vignette` and the table in
//! `crates/larp-game/src/hooks.rs` `AimVignette`), which has it from Darner's
//! vi_patch (`crates/darner-loader/src/vi_patch.rs`, GPL-3.0, TrustNo1,
//! release v2026.12.04.01), one of ZiZc3's VI-Patch effects.

/// The switch: `0` leaves the vignette out.
pub const SWITCH: &str = "VICTORY_POSTFX_AIM_VIGNETTE";

/// How the BLAKE3 (hex) of the executable the offsets are for starts.
const BUILD: &str = "b99f876b74d4a77f";

/// The two blocks' guards by RVA, each ending in the `jne rel8` (`75 xx`)
/// that skips its block when taken.
#[cfg(any(windows, test))]
const SITES: [(u32, &[u8]); 2] = [
    // cmp byte [rip+0x7700ff6], 1; jne +0x27: SPOTMETER_aiming's block.
    (0x0049_6aaf, &[0x80, 0x3d, 0xf6, 0x0f, 0x70, 0x07, 0x01, 0x75, 0x27]),
    // test al, 0x40; sete cl; or cl, bl; test cl, 1; jne +0x43: SPOTMETER_fast's block.
    (
        0x0049_6b47,
        &[0xa8, 0x40, 0x0f, 0x94, 0xc1, 0x08, 0xd9, 0xf6, 0xc1, 0x01, 0x75, 0x43],
    ),
];

/// Whether to patch, from everything but the image's bytes. `None`: the
/// switch does not ask, so nothing is done or said. `Some(Err(why))`: the
/// title's vignette stays.
pub fn wanted(switch_value: Option<&str>, build: &str) -> Option<Result<(), &'static str>> {
    if switch_value.map(str::trim) != Some("0") {
        return None;
    }
    let known = build
        .get(..BUILD.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(BUILD));
    Some(if known {
        Ok(())
    } else {
        Err("not the build it was written for (another executable)")
    })
}

/// Whether an image of `size` bytes, whose bytes at an RVA `read` returns,
/// has the expected guards at both places. `read` is asked only for places
/// inside the image, and only if both are inside.
#[cfg(any(windows, test))]
fn check(size: u32, read: impl Fn(u32, usize) -> Vec<u8>) -> Result<(), String> {
    if SITES
        .iter()
        .any(|&(rva, guard)| u64::from(rva) + guard.len() as u64 > u64::from(size))
    {
        return Err("not the build it was written for (the image is too small)".into());
    }
    let differ: Vec<String> = SITES
        .iter()
        .filter(|&&(rva, guard)| read(rva, guard.len()) != guard)
        .map(|&(rva, _)| format!("+{rva:#x}"))
        .collect();
    if differ.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "not the build it was written for (bytes differ at {})",
            differ.join(" and ")
        ))
    }
}

/// Each guard's `jne rel8`: its RVA and the `jmp rel8` that replaces it.
#[cfg(any(windows, test))]
fn jumps() -> [(u32, [u8; 2]); 2] {
    SITES.map(|(rva, guard)| {
        let at = guard.len() - 2;
        (rva + at as u32, [0xeb, guard[at + 1]])
    })
}

/// The start-up line's text, after the `postfx` label.
#[cfg(any(windows, test))]
fn line(done: &Result<(), String>) -> String {
    match done {
        Ok(()) => {
            let places: Vec<String> = jumps().iter().map(|&(rva, _)| format!("+{rva:#x}")).collect();
            format!(
                "aim and speed vignette left out ({SWITCH}=0): jne -> jmp at {}",
                places.join(" and ")
            )
        }
        Err(why) => format!("aim and speed vignette not left out, the title's stays: {why}"),
    }
}

/// Makes both `jne rel8` a `jmp rel8` in the image of `size` bytes mapped at
/// `base` if both guards hold the expected bytes: both or neither.
#[cfg(windows)]
fn patch(base: u64, size: u32) -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let at = |rva: u32| (base + u64::from(rva)) as *mut u8;
    check(size, |rva, len| {
        // SAFETY: `check` asks only for places inside the mapped image.
        unsafe { std::slice::from_raw_parts(at(rva), len).to_vec() }
    })?;
    let jumps = jumps();
    let mut old = [0u32; 2];
    // Both writable before either is written.
    for (i, &(rva, _)) in jumps.iter().enumerate() {
        // SAFETY: two bytes of the title's code, inside the image.
        if unsafe { VirtualProtect(at(rva).cast(), 2, PAGE_EXECUTE_READWRITE, &mut old[i]) } == 0 {
            for (j, &(rva, _)) in jumps[..i].iter().enumerate().rev() {
                // SAFETY: as above; the protection it had comes back.
                unsafe { VirtualProtect(at(rva).cast(), 2, old[j], &mut old[j]) };
            }
            return Err("the title's code could not be made writable".into());
        }
    }
    for &(rva, jmp) in &jumps {
        // SAFETY: writable since the loop above, before any title thread runs.
        unsafe { at(rva).cast::<[u8; 2]>().write_unaligned(jmp) };
    }
    for (i, &(rva, _)) in jumps.iter().enumerate().rev() {
        // SAFETY: as above; the protection it had comes back.
        unsafe { VirtualProtect(at(rva).cast(), 2, old[i], &mut old[i]) };
    }
    // SAFETY: the whole process's cache, as the other patches of the image do.
    unsafe { FlushInstructionCache(GetCurrentProcess(), std::ptr::null(), 0) };
    Ok(())
}

/// Leaves the aim and speed vignette out of the image of `size` bytes
/// mapped at `base` if [`wanted`] says so and its bytes are the expected
/// ones. Before any title thread runs. Returns what to print at start-up;
/// `None` when the switch does not ask.
#[cfg(windows)]
pub fn at_start(switch_value: Option<&str>, build: &str, base: u64, size: u32) -> Option<String> {
    let done = wanted(switch_value, build)?
        .map_err(str::to_owned)
        .and_then(|()| patch(base, size));
    Some(line(&done))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The BLAKE3 the code knows the build by, in full.
    const KNOWN: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
    const BIG: u32 = 0x0700_0000;

    #[test]
    fn only_0_asks_and_only_the_known_build_is_patched() {
        for kept in [None, Some(""), Some("1"), Some("off")] {
            assert_eq!(wanted(kept, KNOWN), None, "{kept:?}");
        }
        assert_eq!(wanted(Some("0"), KNOWN), Some(Ok(())));
        assert_eq!(wanted(Some(" 0 "), &KNOWN.to_uppercase()), Some(Ok(())));
        assert!(matches!(wanted(Some("0"), "0123"), Some(Err(_))));
        assert!(matches!(wanted(Some("0"), ""), Some(Err(_))));
    }

    #[test]
    fn each_jne_becomes_a_jmp_with_its_displacement() {
        assert_eq!(jumps(), [(0x0049_6ab6, [0xeb, 0x27]), (0x0049_6b51, [0xeb, 0x43])]);
    }

    #[test]
    fn both_guards_are_checked_before_either_is_written() {
        let image = |rva: u32, len: usize| {
            SITES
                .iter()
                .find(|&&(at, _)| at == rva)
                .map_or_else(|| vec![0; len], |&(_, guard)| guard.to_vec())
        };
        assert_eq!(check(BIG, image), Ok(()));
        let second_differs = |rva: u32, len: usize| {
            let mut bytes = image(rva, len);
            if rva == SITES[1].0 {
                bytes[0] ^= 1;
            }
            bytes
        };
        let err = check(BIG, second_differs).unwrap_err();
        assert!(err.contains("+0x496b47") && !err.contains("+0x496aaf"), "{err}");
        assert!(check(0x0049_6b50, image).unwrap_err().contains("too small"));
    }

    #[test]
    fn the_start_up_line_says_what_was_done() {
        assert!(line(&Ok(())).contains("+0x496ab6 and +0x496b51"));
        assert!(line(&Err("why".into())).ends_with("why"));
    }
}
