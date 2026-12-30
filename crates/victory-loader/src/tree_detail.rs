//! Optional tree atlas correction for the standard Series S 720p to 1080p
//! profile. See NOTICE.md for Florida Driving Sim (Task 256) and PengVIn.
//!
//! Only the table reference in the quality setter changes. Keep the original
//! setter, its other input and both outputs. No background work, writes to
//! shared constants, or callbacks. Finer tiles can ask more of the streamer.
//! This does not widen a tree's dither band or change the resident mip budget.

use std::ffi::{OsStr, OsString};

/// Set to 1 to request sharper distant trees at 1280x720 with 1080p MetalFX
/// and MVFG on Series S. May increase texture traffic or shimmer. Off by default.
pub const SWITCH: &str = "VICTORY_IMPOSTER_MIP_BIAS";
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SETTER: usize = 0x05eb_78d0;
const SPAN: usize = 49;
const FINGERPRINT: &str = "f300f68c6ccb5a13";
const TABLE: usize = 0x0615_a110;
const NEXT: usize = 14;
const VALUES: usize = 4;
// Offset of the next instruction within the setter and expected target RVA.
// Each signed displacement occupies the preceding four bytes.
const REFS: [(usize, usize); 4] = [
    (NEXT, TABLE),
    (21, 0x05fc_6ef0),
    (40, 0x0767_6648),
    (48, 0x068b_d134),
];

fn requested(value: Option<&str>) -> bool {
    value == Some("1")
}

fn standard(series_s: bool, get: impl Fn(&str) -> Option<OsString>) -> bool {
    series_s
        && get("VICTORY_OUTPUT").as_deref() == Some(OsStr::new("1920x1080"))
        && get("VICTORY_METAL_UPSCALER").as_deref() == Some(OsStr::new("metalfx"))
        && get("VICTORY_FRAMEGEN").as_deref() == Some(OsStr::new("mvfg"))
        && get("VICTORY_RENDER_SIZE").is_none_or(|s| s == "1280x720")
        && get("VICTORY_METAL_UPSCALE_QHD").is_none_or(|s| s == "0")
        && get("VICTORY_UPSCALER").is_none()
        && get("VICTORY_RENDER_SCALE").is_none()
        && get("VICTORY_FFX_SCALE").is_none()
}

fn supported(build: &str, size: usize, sections: &[victory_pe::SectionInfo]) -> bool {
    const CODE: u32 = 0x6000_0000;
    const DATA: u32 = 0x4000_0000;
    const OUTPUT: u32 = 0xc000_0000;
    let contains = |at: usize, len: usize, flags: u32| {
        let Some(end) = at.checked_add(len).filter(|&n| n <= size) else {
            return false;
        };
        sections.iter().any(|s| {
            let start = s.rva as usize;
            s.characteristics & 0xe000_0000 == flags
                && start <= at
                && end - start <= s.virtual_size as usize
                && (flags == OUTPUT || end - start <= s.file_size as usize)
        })
    };
    build == BUILD
        && contains(SETTER, SPAN, CODE)
        && contains(TABLE, VALUES * 4, DATA)
        && contains(REFS[1].1, VALUES * 4, DATA)
        && contains(REFS[2].1, 4, OUTPUT)
        && contains(REFS[3].1, 4, OUTPUT)
}

fn displacement(next: usize, target: usize) -> Option<[u8; 4]> {
    i32::try_from(target as i128 - next as i128)
        .ok()
        .map(i32::to_le_bytes)
}

fn references_match(code: &[u8; SPAN]) -> bool {
    REFS.iter().all(|&(next, target)| {
        displacement(SETTER + next, target).is_some_and(|d| code[next - 4..next] == d)
    })
}

fn valid_setter(code: &[u8; SPAN]) -> bool {
    &blake3::hash(code).to_hex()[..16] == FINGERPRINT && references_match(code)
}

// Use the width ratio only for this fixed profile. The highest quality
// setting already requests the finest intended atlas level.
fn corrected(levels: [f32; VALUES]) -> Option<[f32; VALUES]> {
    if !levels.iter().all(|x| (-1.0..=0.0).contains(x)) {
        return None;
    }
    let shift = (1280.0_f32 / 1920.0).log2();
    let result = levels.map(|x| (x + shift).max(-1.0));
    (result != levels).then_some(result)
}

/// Read the optional switch during startup only.
///
/// # Safety
/// The main image must be mapped for the process lifetime, match the
/// supplied original hash, and have no running title threads yet.
#[cfg(windows)]
pub unsafe fn apply_asked(image: &crate::LoadedImage, build: &str, series_s: bool) {
    if !requested(std::env::var(SWITCH).ok().as_deref()) {
        return;
    }
    let result = if !standard(series_s, |name| std::env::var_os(name)) {
        Err("requires standard Series S 720p to 1080p MetalFX with MVFG")
    } else {
        // SAFETY: the caller guarantees the mapping and exclusive startup.
        unsafe { install(image, build) }
    };
    match result {
        Ok(()) => println!("tree mips      720p to 1080p correction installed"),
        Err(reason) => println!("tree mips      unchanged ({reason})"),
    }
}

#[cfg(windows)]
unsafe fn install(image: &crate::LoadedImage, build: &str) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Memory::{
        MEM_RELEASE, PAGE_READONLY, VirtualFree, VirtualProtect,
    };

    let info = image.info();
    let size = info.size_of_image as usize;
    if !supported(build, size, &info.sections) {
        return Err("unexpected build or image sections");
    }
    let base = image.base();
    // SAFETY: the whole setter is initialized and readable in the idle image.
    let code = unsafe { ((base + SETTER) as *const [u8; SPAN]).read_unaligned() };
    if !valid_setter(&code) {
        return Err("unexpected quality setter");
    }
    // SAFETY: supported checked all four input cells in a read-only section.
    let input = unsafe { ((base + TABLE) as *const [f32; VALUES]).read_unaligned() };
    let values = corrected(input).ok_or("unexpected or already maximal level offsets")?;
    const PAGE: usize = 4096;
    let page = crate::tls::near_image(base, size, PAGE).map_err(|_| "no nearby data page")?;
    let publish = || {
        let delta = displacement(base + SETTER + NEXT, page as usize).ok_or("out of reach")?;
        let mut old = 0;
        // SAFETY: near_image returned a newly allocated, aligned, writable
        // page. Finish writing it before exposing the reference.
        unsafe {
            page.cast::<[f32; VALUES]>().write(values);
            if VirtualProtect(page.cast(), PAGE, PAGE_READONLY, &mut old) == 0 {
                return Err("could not protect level data");
            }
        }
        let site = NEXT - 4;
        if !crate::patch_code(
            base as u64,
            (SETTER + site) as u32,
            &code[site..NEXT],
            &delta,
        ) {
            return Err("table reference unchanged");
        }
        Ok(())
    };
    // The installed reference needs the page for the life of the process.
    if let Err(reason) = publish() {
        // SAFETY: failure always precedes publication. No one else has the page.
        unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
        return Err(reason);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_profile_only() {
        fn profile(key: &str) -> Option<OsString> {
            Some(match key {
                "VICTORY_OUTPUT" => "1920x1080".into(),
                "VICTORY_METAL_UPSCALER" => "metalfx".into(),
                "VICTORY_FRAMEGEN" => "mvfg".into(),
                _ => return None,
            })
        }
        assert!(requested(Some("1")));
        for option in [None, Some(""), Some("0"), Some("on"), Some("-1")] {
            assert!(!requested(option));
        }
        assert!(standard(true, profile));
        assert!(!standard(false, profile));
        for (key, value, allowed) in [
            ("VICTORY_RENDER_SIZE", "1280x720", true),
            ("VICTORY_RENDER_SIZE", "960x540", false),
            ("VICTORY_METAL_UPSCALE_QHD", "1", false),
            ("VICTORY_OUTPUT", "3840x2160", false),
            ("VICTORY_RENDER_SCALE", "1", false),
            ("VICTORY_UPSCALER", "off", false),
            ("VICTORY_FFX_SCALE", "0.5", false),
            ("VICTORY_METAL_UPSCALER", "off", false),
            ("VICTORY_FRAMEGEN", "off", false),
        ] {
            let configured = |k: &str| {
                if k == key {
                    Some(value.into())
                } else {
                    profile(k)
                }
            };
            assert_eq!(standard(true, configured), allowed, "{key}");
        }
    }

    #[test]
    fn missing_sections_wrong_permissions_or_short_image_abort() {
        fn section(rva: usize, flags: u32, len: u32) -> victory_pe::SectionInfo {
            victory_pe::SectionInfo {
                name: "synthetic".into(),
                characteristics: flags,
                file_offset: 0,
                file_size: len,
                rva: rva as u32,
                virtual_size: len,
            }
        }
        let mut map = [
            section(SETTER, 0x6000_0000, SPAN as u32),
            section(TABLE, 0x4000_0000, 16),
            section(REFS[1].1, 0x4000_0000, 16),
            section(REFS[2].1, 0xc000_0000, 4),
            section(REFS[3].1, 0xc000_0000, 4),
        ];
        // A writable output can be zero-initialized.
        map[3].file_size = 0;
        let size = REFS[2].1 + 4;
        assert!(supported(BUILD, size, &map));
        assert!(!supported(&BUILD[..16], size, &map));
        assert!(!supported(BUILD, size - 1, &map));
        for i in 0..map.len() {
            map[i].characteristics ^= 0x8000_0000;
            assert!(!supported(BUILD, size, &map));
            map[i].characteristics ^= 0x8000_0000;
            map[i].virtual_size -= 1;
            assert!(!supported(BUILD, size, &map));
            map[i].virtual_size += 1;
            if i < 3 {
                map[i].file_size -= 1;
                assert!(!supported(BUILD, size, &map));
                map[i].file_size += 1;
            }
        }
    }

    #[test]
    fn each_reference_and_the_entire_fingerprint_matter() {
        // Synthetic bytes, with just the four relative offsets supplied.
        let mut code = [0; SPAN];
        for (next, target) in REFS {
            let offset = (target as i64 - (SETTER + next) as i64) as i32;
            code[next - 4..next].copy_from_slice(&offset.to_le_bytes());
        }
        assert!(references_match(&code));
        assert!(!valid_setter(&code));
        for (next, _) in REFS {
            code[next - 1] ^= 1;
            assert!(!references_match(&code));
            code[next - 1] ^= 1;
        }
        let high = i32::MAX as usize;
        assert_eq!(displacement(0, high), Some(i32::MAX.to_le_bytes()));
        assert_eq!(displacement(high + 1, 0), Some(i32::MIN.to_le_bytes()));
        assert_eq!(displacement(0, high + 1), None);
        assert_eq!(displacement(high + 2, 0), None);
    }

    #[test]
    fn use_the_width_ratio_without_doubling_the_bias() {
        let levels = corrected([0.0, -0.125, -0.625, -1.0]).unwrap();
        assert!((levels[0] + 0.584_962_5).abs() < 1e-6);
        assert!((levels[1] - levels[0] + 0.125).abs() < 1e-6);
        assert_eq!(&levels[2..], &[-1.0, -1.0]);
        assert_eq!(corrected([-1.0; VALUES]), None);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.01, -1.01] {
            assert_eq!(corrected([-0.4, -0.2, bad, 0.0]), None);
        }
    }
}
