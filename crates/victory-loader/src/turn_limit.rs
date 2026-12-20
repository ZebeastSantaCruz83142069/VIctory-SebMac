//! The title's limit on the camera's turn between two frames, taken out
//! (`VICTORY_TURN_LIMIT_PATCH=1`; off unless asked).
//!
//! When the camera turns faster than a rate (about 330 degrees a second)
//! times the frame's time, the title turns the last frame's camera towards
//! this frame's before it works out motion vectors, so a fast turn's motion
//! vectors are far too short. An upscaler that follows motion vectors then
//! smears and breaks up what moves across the screen for the length of the
//! turn. The branch that takes that path is one `ja rel32`; made six NOPs,
//! the motion vectors are those of the turn as it was.
//!
//! From vodka-macos e64c6ae (mathiash98/vodka-macos, GPL-3:
//! `crates/larp-game/src/hooks.rs` `turn_limit`, applied by
//! `apps/larp/src/hooks.rs`; there from SAS CNF LARP LAUNCHER 1.4.2 by
//! SASKOMANDO, GPL-3.0, 3c3ed03, via larpcity/larp #3362). It matters to an
//! upscaler given the title's motion vectors (`VICTORY_METAL_UPSCALER`), and
//! changes what the title's own upscaler sees too, so it has a switch of its
//! own. Written to the mapped image before any title thread runs, and only
//! if the executable is the build the offset is for (by its BLAKE3) and the
//! six bytes there are the expected ones.
//!
//! One start-up line says what was done. Only an offset and a short byte
//! pattern of the build are stored here (docs/asset-policy.md).

/// The switch: `1` takes the limit out; unset or anything else leaves the
/// title as it is and says nothing.
pub const SWITCH: &str = "VICTORY_TURN_LIMIT_PATCH";

/// How the BLAKE3 (hex) of the executable the offset is for starts.
const BUILD: &str = "b99f876b74d4a77f";

/// Where the branch is, by RVA.
const RVA: u32 = 0x0087_52d4;

/// The branch: `ja +0x326`.
const JA: [u8; 6] = [0x0f, 0x87, 0x26, 0x03, 0x00, 0x00];

/// What goes there: six NOPs, the way of a slow turn.
const NOPS: [u8; 6] = [0x90; 6];

/// Whether to patch, from everything but the image's bytes. `None`: not
/// asked for, so nothing is done or said. `Some(Err(why))`: asked for, and
/// the title stays as it is. `switch_value` is the value of [`SWITCH`] and
/// `build` the BLAKE3 (hex) of the original executable.
pub fn wanted(switch_value: Option<&str>, build: &str) -> Option<Result<(), &'static str>> {
    if switch_value.map(str::trim) != Some("1") {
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

/// The start-up line's text, after the `turn limit` label.
fn line(done: &Result<(), &'static str>) -> String {
    match done {
        Ok(()) => format!(
            "taken out at +{RVA:#x}: the motion vectors of a fast turn are the turn's own ({SWITCH}=1)"
        ),
        Err(why) => format!("left in, the motion vectors of fast turns stay short ({SWITCH}=1): {why}"),
    }
}

/// Takes the limit out of the image of `size` bytes mapped at `base` if
/// [`wanted`] says so and its bytes are the expected ones. Before any title
/// thread runs. Returns what to print at start-up; `None` when not asked for.
#[cfg(windows)]
pub fn at_start(switch_value: Option<&str>, build: &str, base: u64, size: u32) -> Option<String> {
    let done = wanted(switch_value, build)?.and_then(|()| {
        if u64::from(RVA) + JA.len() as u64 > u64::from(size) {
            Err("not the build it was written for (the image is too small)")
        } else if crate::patch_code(base, RVA, &JA, &NOPS) {
            Ok(())
        } else {
            Err("the bytes there are not the expected ones, or the code could not be made writable")
        }
    });
    Some(line(&done))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    /// vodka-macos's numbers, and what makes six NOPs safe: the place holds
    /// one whole instruction, a `ja rel32`, and nothing else is moved.
    #[test]
    fn the_branch_is_a_ja_made_nops_of_its_length() {
        assert_eq!(RVA, 0x87_52d4);
        assert_eq!(JA[..2], [0x0f, 0x87], "ja rel32");
        assert_eq!(i32::from_le_bytes(JA[2..].try_into().unwrap()), 0x326);
        assert_eq!(JA.len(), NOPS.len());
        assert!(NOPS.iter().all(|&b| b == 0x90));
    }

    #[test]
    fn only_1_asks_for_it() {
        for value in [None, Some(""), Some("0"), Some("on"), Some("yes"), Some("2")] {
            assert_eq!(wanted(value, KNOWN), None, "{value:?}");
        }
        assert_eq!(wanted(Some("1"), KNOWN), Some(Ok(())));
        assert_eq!(wanted(Some(" 1 "), KNOWN), Some(Ok(())));
        assert_eq!(wanted(Some("1"), &KNOWN.to_uppercase()), Some(Ok(())));
    }

    #[test]
    fn another_build_is_left_alone() {
        let other = "c99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
        for build in [other, "", "b99f876b", "unknown"] {
            let why = wanted(Some("1"), build).unwrap().unwrap_err();
            assert!(why.contains("not the build"), "{build:?}: {why}");
        }
        assert!(KNOWN.starts_with(BUILD));
    }

    #[test]
    fn the_line_says_where_or_why_not() {
        let on = line(&Ok(()));
        assert!(on.starts_with("taken out at +0x8752d4: ") && on.contains("VICTORY_TURN_LIMIT_PATCH=1"), "{on}");
        let off = line(&Err("why"));
        assert!(off.starts_with("left in, ") && off.ends_with(": why"), "{off}");
    }

    /// The write itself, on memory of our own in place of the image.
    #[cfg(windows)]
    #[test]
    fn the_six_bytes_are_written_only_over_the_branch() {
        let mut image = vec![0u8; 0x88_0000];
        let (base, size) = (image.as_mut_ptr() as u64, image.len() as u32);
        let at = RVA as usize;
        // Other bytes there: left alone, and said.
        let line = at_start(Some("1"), KNOWN, base, size).unwrap();
        assert!(line.starts_with("left in, "), "{line}");
        assert_eq!(image[at..][..6], [0; 6]);
        image[at..][..6].copy_from_slice(&JA);
        // Not asked for: nothing.
        assert_eq!(at_start(None, KNOWN, base, size), None);
        assert_eq!(image[at..][..6], JA);
        let line = at_start(Some("1"), KNOWN, base, size).unwrap();
        assert!(line.starts_with("taken out at +0x8752d4"), "{line}");
        assert_eq!(image[at..][..6], NOPS);
        assert_eq!((image[at - 1], image[at + 6]), (0, 0), "six bytes and no more");
        // A second time the bytes are not the expected ones.
        assert!(at_start(Some("1"), KNOWN, base, size).unwrap().starts_with("left in, "));
        // An image that ends before the place is not read.
        assert!(at_start(Some("1"), KNOWN, base, RVA + 5).unwrap().contains("too small"));
    }
}
