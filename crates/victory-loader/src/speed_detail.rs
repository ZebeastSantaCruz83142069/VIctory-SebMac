//! The title's cut of texture detail at driving speed, taken out
//! (`VICTORY_SPEED_DETAIL_PATCH=1`, or in part with `=2`; off unless asked).
//!
//! The title gives the textures of each entity one of four bands of detail by
//! its distance: band 3, the nearest, has four streamed levels, band 0 one.
//! In a road vehicle at a speed of 28 and more (metres a second by all that
//! was read, about 100 km/h) one function (+0x4fcab50) goes over every
//! request to raise a band. What the scene streamer scores 7 or more (in
//! view, and around the camera, large, or close to the view's axis) gets
//! band 2 at most, or 1 while the camera looks aside or back; everything
//! else gets band 0, even where it stood at 1 or 2. So at speed the finest
//! level of the road ahead is left out, and what comes near beside the road
//! loses levels it had, until the vehicle is slower than 28 again.
//!
//! With the switch that function answers with the band asked for, as it does
//! below 28: one `jne` made a `jmp`. The title's other rules for speed stay,
//! above all its limits on one texture job (512 changes, 1,024 blocks, 128
//! first loads), so a job does not grow; there is more for the jobs to do,
//! and more memory in use, while driving fast. How much is not measured.
//!
//! `VICTORY_SPEED_DETAIL_PATCH=2` is the smaller change, for the case that `1`
//! asks more of the streaming than it can do: what scores 7 or more gets the
//! band asked for while the camera looks ahead (1 while it looks aside or
//! back, as before), and everything else keeps the band it has instead of
//! dropping to 0. Nothing that is not important rises at speed.
//!
//! `VICTORY_SPEED_DETAIL_PATCH=cut-always` is a diagnostic that does the
//! opposite: the cut acts in a road vehicle at every speed, a parked one's too.
//! Pictures from the same parked car with it and without it show what the cut
//! takes away, without a drive that repeats itself.
//!
//! That the title lowers detail above a speed, and where its speed is kept,
//! is from WinMac pull request 301 by froziiik (sahib453/WinMac, 4916bf9,
//! GPL-3.0-or-later, not merged there), which holds the threshold itself out
//! of reach from a thread. That lifts the limits on a job and the title's
//! priorities for fast driving as well; this changes the bands alone.
//!
//! Written to the mapped image before any title thread runs, and only if the
//! executable is the build the offset is for (by its BLAKE3) and the bytes
//! there are the expected ones. One start-up line says what was done. Only an
//! offset and a short byte pattern of the build are stored here
//! (docs/asset-policy.md).

/// The switch: `1` takes the cut out; unset or anything else leaves the
/// title as it is and says nothing.
pub const SWITCH: &str = "VICTORY_SPEED_DETAIL_PATCH";

/// How the BLAKE3 (hex) of the executable the offset is for starts.
const BUILD: &str = "b99f876b74d4a77f";

/// Code of the title at an RVA: the bytes there and those put in their place.
type Change = (u32, &'static [u8], &'static [u8]);

/// `=1`. The function's start: a band not above the current one is answered
/// as asked, and so is any band outside a road vehicle (the `jne -12` at the
/// end). With it a `jmp` every band is.
const WHOLE: &[Change] = &[(
    0x04fc_ab50,
    &[0x38, 0xd1, 0x77, 0x03, 0x89, 0xc8, 0xc3, 0x80, 0x3d, 0xbf, 0xcc, 0x90, 0x04, 0x01, 0x75, 0xf4],
    &[0x38, 0xd1, 0x77, 0x03, 0x89, 0xc8, 0xc3, 0x80, 0x3d, 0xbf, 0xcc, 0x90, 0x04, 0x01, 0xeb, 0xf4],
)];

/// `=2`. Under the score the answer is the current band (`mov cl, dl`) and
/// not 0 (`xor ecx, ecx`); from it on, looking ahead, it is the band asked
/// for (`mov eax, edx`) and not that or 2 (`cmovb eax, edx`).
const AHEAD: &[Change] = &[
    (0x04fc_ab88, &[0x76, 0x05, 0x31, 0xc9, 0x89, 0xc8, 0xc3], &[0x76, 0x05, 0x88, 0xd1, 0x89, 0xc8, 0xc3]),
    (
        0x04fc_ab9e,
        &[0xb8, 0x02, 0x00, 0x00, 0x00, 0x0f, 0x42, 0xc2, 0xc3],
        &[0xb8, 0x02, 0x00, 0x00, 0x00, 0x89, 0xd0, 0x90, 0xc3],
    ),
];

/// `=cut-always`: the compare of the speed with the threshold stays, the `jb`
/// after it that answers with the band asked for goes.
const ALWAYS: &[Change] = &[(
    0x04fc_ab68,
    &[0xc5, 0xf8, 0x2e, 0x05, 0xc0, 0xcc, 0x90, 0x04, 0x72, 0xe2],
    &[0xc5, 0xf8, 0x2e, 0x05, 0xc0, 0xcc, 0x90, 0x04, 0x90, 0x90],
)];

/// How much of the cut is taken out, or that it is to act always.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Whole,
    Ahead,
    Always,
}

impl Form {
    fn changes(self) -> &'static [Change] {
        match self {
            Form::Whole => WHOLE,
            Form::Ahead => AHEAD,
            Form::Always => ALWAYS,
        }
    }

    fn value(self) -> &'static str {
        match self {
            Form::Whole => "1",
            Form::Ahead => "2",
            Form::Always => "cut-always",
        }
    }
}

/// Whether to patch, from everything but the image's bytes. `None`: not
/// asked for, so nothing is done or said. The other half is `Err(why)` where
/// it was asked for and the title stays as it is. `switch_value` is the value
/// of [`SWITCH`] and `build` the BLAKE3 (hex) of the original executable.
pub fn wanted(switch_value: Option<&str>, build: &str) -> Option<(Form, Result<(), &'static str>)> {
    let form = match switch_value.map(str::trim) {
        Some("1") => Form::Whole,
        Some("2") => Form::Ahead,
        Some("cut-always") => Form::Always,
        _ => return None,
    };
    let known = build
        .get(..BUILD.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(BUILD));
    Some((form, if known { Ok(()) } else { Err("not the build it was written for (another executable)") }))
}

/// The start-up line's text, after the `speed detail` label.
fn line(form: Form, done: &Result<(), &'static str>) -> String {
    let (rva, value) = (form.changes()[0].0, form.value());
    match (done, form) {
        (Ok(()), Form::Whole) => {
            format!("the cut taken out at +{rva:#x}: textures get the same detail at speed ({SWITCH}={value})")
        }
        (Ok(()), Form::Ahead) => format!(
            "the cut taken out in part at +{rva:#x}: at speed what is large or ahead gets its detail, the rest keeps what it has ({SWITCH}={value})"
        ),
        (Ok(()), Form::Always) => {
            format!("a diagnostic: cut in a road vehicle at every speed, a parked one's too, at +{rva:#x} ({SWITCH}={value})")
        }
        (Err(why), _) => format!("left cut at speed, as the title has it ({SWITCH}={value}): {why}"),
    }
}

/// Takes the cut out of the image of `size` bytes mapped at `base` if
/// [`wanted`] says so and its bytes are the expected ones, at every place
/// before any is written. Before any title thread runs. Returns what to print
/// at start-up; `None` when not asked for.
#[cfg(windows)]
pub fn at_start(switch_value: Option<&str>, build: &str, base: u64, size: u32) -> Option<String> {
    let (form, known) = wanted(switch_value, build)?;
    let done = known.and_then(|()| {
        let changes = form.changes();
        if changes.iter().any(|(rva, old, _)| u64::from(*rva) + old.len() as u64 > u64::from(size)) {
            return Err("not the build it was written for (the image is too small)");
        }
        // SAFETY: inside the mapped image, checked above; no title thread runs yet.
        let there = |&(rva, old, _): &Change| unsafe {
            std::slice::from_raw_parts((base + u64::from(rva)) as *const u8, old.len()) == old
        };
        if changes.iter().all(there) && changes.iter().all(|&(rva, old, new)| crate::patch_code(base, rva, old, new)) {
            Ok(())
        } else {
            Err("the bytes there are not the expected ones, or the code could not be made writable")
        }
    });
    Some(line(form, &done))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    /// `=1` changes one byte, `jne rel8` to `jmp rel8`, and both go back to
    /// the `mov eax, ecx ; ret` that answers with the band asked for.
    #[test]
    fn one_branch_becomes_unconditional() {
        let (_, old, new) = WHOLE[0];
        let changed: Vec<usize> = (0..old.len()).filter(|&i| old[i] != new[i]).collect();
        assert_eq!(changed, [14]);
        assert_eq!((old[14], new[14]), (0x75, 0xeb));
        let to = 16 + i32::from(old[15] as i8);
        assert_eq!(old[to as usize..][..3], [0x89, 0xc8, 0xc3]);
    }

    /// `=2` changes two instructions for others of the same length and leaves
    /// what is round them.
    #[test]
    fn two_instructions_change_in_the_smaller_form() {
        let changed = |(_, old, new): &Change| {
            assert_eq!(old.len(), new.len());
            (0..old.len()).filter(|&i| old[i] != new[i]).collect::<Vec<_>>()
        };
        assert_eq!(changed(&AHEAD[0]), [2, 3]);
        assert_eq!(changed(&AHEAD[1]), [5, 6, 7]);
        // Neither lies in what `=1` changes.
        assert!(AHEAD.iter().all(|&(rva, ..)| rva >= WHOLE[0].0 + WHOLE[0].1.len() as u32));
    }

    /// `=cut-always` takes the branch after the compare out, which goes back to
    /// the answer with the band asked for, and nothing else.
    #[test]
    fn the_diagnostic_takes_out_the_branch_on_the_speed() {
        let (rva, old, new) = ALWAYS[0];
        let changed: Vec<usize> = (0..old.len()).filter(|&i| old[i] != new[i]).collect();
        assert_eq!((old.len(), changed), (new.len(), vec![8, 9]));
        assert_eq!((old[8], &new[8..]), (0x72, &[0x90, 0x90][..]));
        assert_eq!(rva as i32 + 10 + i32::from(old[9] as i8), WHOLE[0].0 as i32 + 4);
        assert_eq!(wanted(Some("cut-always"), KNOWN), Some((Form::Always, Ok(()))));
        assert!(line(Form::Always, &Ok(())).starts_with("a diagnostic: "));
    }

    #[test]
    fn only_1_and_2_ask_for_it() {
        for value in [None, Some(""), Some("0"), Some("on"), Some("yes"), Some("3"), Some("12"), Some("cut")] {
            assert_eq!(wanted(value, KNOWN), None, "{value:?}");
        }
        assert_eq!(wanted(Some("1"), KNOWN), Some((Form::Whole, Ok(()))));
        assert_eq!(wanted(Some(" 2 "), KNOWN), Some((Form::Ahead, Ok(()))));
        assert_eq!(wanted(Some("1"), &KNOWN.to_uppercase()), Some((Form::Whole, Ok(()))));
    }

    #[test]
    fn another_build_is_left_alone() {
        let other = "c99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
        for build in [other, "", "b99f876b", "unknown"] {
            for value in ["1", "2"] {
                let why = wanted(Some(value), build).unwrap().1.unwrap_err();
                assert!(why.contains("not the build"), "{build:?}: {why}");
            }
        }
        assert!(KNOWN.starts_with(BUILD));
    }

    #[test]
    fn the_line_says_where_or_why_not() {
        let on = line(Form::Whole, &Ok(()));
        assert!(on.contains("taken out at +0x4fcab50: ") && on.contains("VICTORY_SPEED_DETAIL_PATCH=1"), "{on}");
        let part = line(Form::Ahead, &Ok(()));
        assert!(part.contains("in part at +0x4fcab88: ") && part.contains("VICTORY_SPEED_DETAIL_PATCH=2"), "{part}");
        let off = line(Form::Ahead, &Err("why"));
        assert!(off.starts_with("left cut at speed") && off.ends_with("=2): why"), "{off}");
    }

    /// The writes themselves, on memory of our own in place of the image. Only
    /// the function's page is touched, so the rest is never really there.
    #[cfg(windows)]
    #[test]
    fn the_code_is_written_only_over_the_expected_bytes() {
        let end = AHEAD[1].0 + AHEAD[1].1.len() as u32;
        let mut image = vec![0u8; end as usize + 0x1000];
        let (base, size) = (image.as_mut_ptr() as u64, image.len() as u32);
        let put = |image: &mut [u8], changes: &[Change]| {
            for (rva, old, _) in changes {
                image[*rva as usize..][..old.len()].copy_from_slice(old);
            }
        };
        let has = |image: &[u8], changes: &[Change], new: bool| {
            changes.iter().all(|(rva, old, by)| image[*rva as usize..][..old.len()] == **if new { by } else { old })
        };
        for (value, form) in [("1", Form::Whole), ("2", Form::Ahead)] {
            image[WHOLE[0].0 as usize..end as usize].fill(0);
            // Other bytes there: left alone, and said.
            let line = at_start(Some(value), KNOWN, base, size).unwrap();
            assert!(line.starts_with("left cut at speed"), "{line}");
            assert!(image[WHOLE[0].0 as usize..end as usize].iter().all(|&b| b == 0));
            put(&mut image, WHOLE);
            put(&mut image, AHEAD);
            // Not asked for: nothing.
            assert_eq!(at_start(None, KNOWN, base, size), None);
            assert!(has(&image, WHOLE, false) && has(&image, AHEAD, false));
            let line = at_start(Some(value), KNOWN, base, size).unwrap();
            assert!(line.starts_with("the cut taken out"), "{line}");
            assert_eq!((has(&image, WHOLE, true), has(&image, AHEAD, true)), (form == Form::Whole, form == Form::Ahead));
            assert_eq!((has(&image, WHOLE, false), has(&image, AHEAD, false)), (form == Form::Ahead, form == Form::Whole));
            // A second time the bytes are not the expected ones.
            let again = at_start(Some(value), KNOWN, base, size).unwrap();
            assert!(again.starts_with("left cut at speed"), "{again}");
        }
        // One of two places with other bytes: neither is written.
        put(&mut image, AHEAD);
        image[AHEAD[1].0 as usize] ^= 1;
        let before = image[AHEAD[0].0 as usize..end as usize].to_vec();
        assert!(at_start(Some("2"), KNOWN, base, size).unwrap().starts_with("left cut at speed"));
        assert_eq!(image[AHEAD[0].0 as usize..end as usize], before);
        // An image that ends before the place is not read.
        let short = at_start(Some("1"), KNOWN, base, WHOLE[0].0 + 15).unwrap();
        assert!(short.contains("too small"), "{short}");
    }
}
