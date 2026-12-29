//! macOS port: faults of the title's own programs put right in the console
//! code before anything reads it, each program by its code's length and
//! FNV-1a, so any other build of it is left as it is.
//!
//! `VICTORY_FOG_FIX=1` ([`super::Options::fog_fix`]): CS_GenerateRayCoords
//! (022eb4531da1421b), the atmospheric fog's classifier. Each group emits a
//! 2x2 block of fog reconstruction tiles into one of two compacted lists (an
//! atomic reservation, then a store of the packed x:y). The last group can
//! reach one tile past the visible grid on either axis; a padded lane then
//! takes a list slot, and valid tiles are left out of the indirect
//! reconstruction: rectangular patches of the previous frame's sky while the
//! view pans past a bright one. Each lane past the grid is masked after the
//! barriers and the intermediate texture writes and before the reservation,
//! with the dimensions of the list stride. The last instruction keeps its
//! offset: a PC-relative table follows the code.
//!
//! From WinMac 3c6cd9a (Parsa Jiravand, GPL-3.0-or-later,
//! `crates/winmac-shader/src/emit/water.rs`), whose commit credits
//! geektechniquestudios and rinsrevenge for the fix. The words below are the
//! fix's, not the title's.
//!
//! `VICTORY_WATER_FIX=1` ([`super::Options::water_fix`]): seven of the water's
//! programs read memory that the console wrote and the host does not.
//!
//! - [`WATER_CODE`]: a tile whose thread 0 is a dry pixel reads shared words
//!   nothing wrote (black 16x16 blocks along the waterline); an election across
//!   a console wave that the host runs as two reserves the wrong list slots
//!   (dark blocks on open water); a block's second triangle misses its corner
//!   (diamond holes). Each stretch gives the same result on the console.
//! - CS_TemporalResolve2_Water's two five-tap fallback searches
//!   ([`water_fallback_load`]) take a neighbour's reflected radiance without the
//!   ray-ID test the program makes at its centre and its 85 guided taps. Where
//!   no ray was traced the texel holds what another pass left in aliased memory:
//!   coloured specks along every edge between water and what stands in it. The
//!   lowering reads the ray ID at the same texel and takes black if rejected.
//!
//! From WinMac 49279d0 (Parsa Jiravand, GPL-3.0-or-later, the same file), which
//! credits Nerr, aqu1nex, TibixDev, iceboerg00 and PoolBoyVI.

use crate::dxbc::{Container, FourCC};
use crate::native::NativeProgram;

/// `words` in place of what the program of `len` bytes and FNV-1a `fnv` holds
/// from byte `from` (as many).
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    words: &'static [u32],
}

const FOG: (usize, u64) = (2240, 0x344d_95a2_00f6_26b7);
/// The program's container by its BLAKE3 (the first 16 hex digits).
const FOG_PROGRAM: &str = "022eb4531da1421b";

const FOG_CODE: [Code; 4] = [
    Code {
        len: FOG.0,
        fnv: FOG.1,
        from: 0x708,
        words: &[
            0xBF88_002A, // s_cbranch_execz 0x7b4 (the same exit, after the last barrier)
            0xF424_0318, // s_buffer_load_dwordx2 s[12:13], s[48:51], 0xb90 (width, height)
            0xFA00_0B90,
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        ],
    },
    Code {
        len: FOG.0,
        fnv: FOG.1,
        from: 0x750,
        words: &[
            0x7DA8_000C, // v_cmpx_gt_u32 s12, v0 (x < width)
            0x7DA8_0A0D, // v_cmpx_gt_u32 s13, v5 (y < height)
            0xBF88_0016, // s_cbranch_execz 0x7b4 (before the atomic and the store)
        ],
    },
    Code {
        len: FOG.0,
        fnv: FOG.1,
        from: 0x76c,
        words: &[
            0xD501_0002, // v_cndmask_b32 v2, 1, 0, s4 (the list, its XOR folded in)
            0x0011_0081,
            0xD76F_0000, // v_lshl_or_b32 v0, v0, 16, v5 (x:y packed)
            0x0415_2100,
            0x7E02_0280, // v_mov_b32 v1, 0 (a channel nothing reads)
        ],
    },
    Code {
        len: FOG.0,
        fnv: FOG.1,
        from: 0x798,
        words: &[0x9304_0D0C], // s_mul_i32 s4, s12, s13 (the list stride)
    },
];

const S_NOP: u32 = 0xBF80_0000;

/// CS_TV_Tiled, TV_Tiled_LocalLights, CS_TransmissionVolumetrics and its
/// VolumePortalsOnly form, VS_WaterResolveTiled_Variant, TV_GenerateTiles.
const TILED: (usize, u64) = (14528, 0xdd96_a4a9_16a1_62b7);
const LOCAL_LIGHTS: (usize, u64) = (22592, 0x8ea4_3934_218a_8a8f);
const VOLUMETRICS: (usize, u64) = (44800, 0x19f9_5310_bb6c_3a94);
const PORTALS: (usize, u64) = (44032, 0x3167_8bb5_96b1_579e);
const RESOLVE_TILES: (usize, u64) = (704, 0x38bf_6bf8_a176_2414);
const GENERATE_TILES: (usize, u64) = (2112, 0x377a_8d97_4fb8_631f);

const fn code((len, fnv): (usize, u64), from: usize, words: &'static [u32]) -> Code {
    Code { len, fnv, from, words }
}

/// The water's stretches. The first six drop the `v_cmpx_eq_u32 exec, 0, ..`
/// that lets thread 0 alone write a tile's two shared words: every water lane
/// writes the same two constants instead.
const WATER_CODE: [Code; 10] = [
    code(TILED, 0x224, &[S_NOP]),
    code(LOCAL_LIGHTS, 0x238, &[S_NOP]),
    code(VOLUMETRICS, 0x1c0, &[S_NOP]),
    code(VOLUMETRICS, 0x58b8, &[S_NOP]),
    code(PORTALS, 0x1c0, &[S_NOP]),
    code(PORTALS, 0x5728, &[S_NOP]),
    // The light-bit loop carries its bits through v105 and reads them back
    // with v_readfirstlane; a host wave with none of the region's lanes reads
    // what nothing wrote and loops to the limit. The scalar moves itself.
    code(LOCAL_LIGHTS, 0x3030, &[
        0xBED8_0300, // s_mov_b32 s88, s0 (v_mov_b32 v105, s0)
        0xBF82_0002, // s_branch 0x3040, as in the title's code
        0xBED8_0306, // s_mov_b32 s88, s6 (v_mov_b32 v105, s6)
        S_NOP,
        S_NOP, // (v_readfirstlane_b32 s88, v105)
    ]),
    // The corner of each vertex of a 128x128 block without vcc: v3 =
    // ((place + 1) >> 1) & 2 added to v0, so the second triangle covers it.
    code(RESOLVE_TILES, 0x1a4, &[
        0x7E0A_540F, // v_rcp_f32 v5, s15
        0x7E02_0D01, // v_cvt_f32_u32 v1, v1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x2C06_0682, // v_lshrrev_b32 v3, 2, v3 (the block)
        0x1608_0686, // v_mul_u32_u24 v4, 6, v3
        0x4C06_0900, // v_sub_nc_u32 v3, v0, v4 (the place in the block)
        0x7E08_540E, // v_rcp_f32 v4, s14
        0x4A06_0681, // v_add_nc_u32 v3, 1, v3
        0x2C06_0681, // v_lshrrev_b32 v3, 1, v3
        0x3606_0682, // v_and_b32 v3, 2, v3
        0x4A00_0700, // v_add_nc_u32 v0, v0, v3
        0x0E08_08FF, // v_mul_legacy_f32 v4, lit(0x43800000), v4
        0x4380_0000,
        S_NOP,
    ]),
    // Each allocation elects one lane that adds the lane count; a console wave
    // the host runs as two takes slots the other half reserved. Every lane
    // adds 1 and takes the atomic's own result as its slot.
    code(GENERATE_TILES, 0x6c8, &[
        S_NOP,       // (v_cmpx_eq_i32 exec, s14, v6: the election)
        0xBF88_0005, // s_cbranch_execz
        0xBE82_0381, // s_mov_b32 s2, 1 (s_bcnt1_i32_b64 s2, s[2:3])
        0x7E0A_0202, // v_mov_b32 v5, s2
        S_NOP,
        0xE0C8_4000, // buffer_atomic_add v5, off, s[36:39], 0 glc (dword 0)
        0x8009_0500,
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        0x7E0C_0280, // v_mov_b32 v6, 0 (v_mbcnt_lo_u32_b32)
        S_NOP,
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0xBE82_0380, // s_mov_b32 s2, 0 (v_readfirstlane_b32 s2, v5)
        0x7E0A_0305, // v_mov_b32 v5, v5 (v_mbcnt_hi_u32_b32)
        S_NOP,
    ]),
    code(GENERATE_TILES, 0x72c, &[
        S_NOP,       // (the same election for the second list)
        0xBF88_0005,
        0xBE82_0381,
        0x7E0A_0202,
        S_NOP,
        0xE0C8_4020, // buffer_atomic_add v5, off, s[36:39], 0 offset:32 glc (dword 8)
        0x8009_0500,
        0xBEFE_040C,
        0xF420_008E, // s_buffer_load_dword s2, s[28:31], 0xbc
        0xFA00_00BC,
        0x7E0C_0280,
        S_NOP,
        0xBF8C_3F70,
        0xBE83_0380, // s_mov_b32 s3, 0 (v_readfirstlane_b32 s3, v5)
        0x7E0A_0305,
        S_NOP,
    ]),
];

/// CS_TemporalResolve2_Water by its code's length and FNV-1a.
const WATER_RESOLVE: (usize, u64) = (78_528, 0x50dd_1599_dd20_8467);
/// The byte offsets of its two five-tap fallback searches' radiance loads.
const WATER_FALLBACK_LOADS: [usize; 10] =
    [0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c, 0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594];
/// (root parameter, dword in its table) of the radiance it searches and of the ray IDs.
pub(super) const WATER_RADIANCE: (u8, u32) = (1, 13 * 8);
pub(super) const WATER_RAY_ID: (u8, u32) = (1, 6 * 8);
/// Set in a texel's ray ID when its ray is rejected (also the no-ray sentinel).
pub(super) const WATER_REJECT_BIT: u32 = 1 << 29;

/// The seven programs' containers by their BLAKE3 (the first 16 hex digits).
const WATER_PROGRAMS: [&str; 7] = [
    "9a33a94e28209a2f", // CS_TemporalResolve2_Water
    "5dc3b25986622949", // CS_TV_Tiled
    "6f225b641c5b0708", // TV_Tiled_LocalLights
    "6871d6e4b3ac9a10", // CS_TransmissionVolumetrics
    "a10179ab7eda0dc3", // CS_TransmissionVolumetrics_VolumePortalsOnly
    "24abbd85477b8da6", // VS_WaterResolveTiled_Variant
    "1aa247ed3653b616", // TV_GenerateTiles
];

/// Whether an image atomic (`op` of `image_atomic_<op>`) on an unordered view
/// of DXIL kind `kind`, `wide` for 64 bits, `glc` where its old value is read,
/// is one that `lower/mac.rs` (`Lower::byte_or`) can aim at a single byte:
/// an `or` of 32 bits on a 2D picture whose result nothing reads.
pub(super) fn sets_a_bit(op: &str, kind: u32, wide: bool, glc: bool) -> bool {
    op == "or" && kind == 2 && !wide && !glc
}

/// Whether the code word `w` starts an instruction [`sets_a_bit`] is true of:
/// `image_atomic_or` (0x19 of the MIMG encoding, opcode bit 7 clear) with
/// `dim` 2D, one data dword and `glc` clear.
fn sets_a_bit_word(w: u32) -> bool {
    w >> 26 == 0x3C && w >> 18 & 0x7F == 0x19 && w & 1 == 0 && w >> 3 & 7 == 1 && w >> 8 & 0xF == 1 && w >> 13 & 1 == 0
}

/// Whether a program in the container sets bits of an unordered 2D picture in
/// one step ([`super::Options::narrow_or`] is for those alone). The code's
/// words are looked at one by one, not decoded: a constant that happens to
/// look like the instruction makes the answer yes for a program that does not
/// need it, which only gives it a translation of its own.
pub fn sets_bits_in_pictures(container: &[u8]) -> bool {
    let Ok(c) = Container::parse(container) else { return false };
    let Some(part) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else { return false };
    crate::native_programs(part.data).is_ok_and(|programs| {
        programs.iter().any(|p| {
            p.code.chunks_exact(4).any(|w| sets_a_bit_word(u32::from_le_bytes([w[0], w[1], w[2], w[3]])))
        })
    })
}

/// Whether a water fix is for the program whose container has the BLAKE3 `hash` (hex).
pub fn water_fix_for(hash: &str) -> bool {
    WATER_PROGRAMS.iter().any(|p| hash.starts_with(p))
}

/// Whether `code` is the water's resolve, whose fallback loads the lowering changes.
pub(super) fn is_water_resolve(code: &[u8]) -> bool {
    code.len() == WATER_RESOLVE.0 && fnv(code) == WATER_RESOLVE.1
}

/// Whether the image load at byte `offset` of the water's resolve is a fallback search's.
pub(super) fn water_fallback_load(offset: usize) -> bool {
    WATER_FALLBACK_LOADS.contains(&offset)
}

/// Whether the fog fix is for the program whose container has the BLAKE3 `hash` (hex).
pub fn fog_fix_for(hash: &str) -> bool {
    hash.starts_with(FOG_PROGRAM)
}

/// ZverDVD 0.6.5 (shadow_tile.rs, GPL-3.0-or-later). These two 16x16
/// programs use four wave64 reductions to classify a sun-shadow tile.
/// Skipping a reduction per wave prevents both 32-lane halves from
/// exchanging their depth extrema at a group barrier. The later store
/// still checks the count of marked pixels. Only the earlier skip goes.
const TILE_WORDS: usize = 55;
const TILE_SKIP: usize = 6;
const TILE_SECTION: u64 = 0x380D_948A_5FD6_96B9;

/// Identity and location of a verified reduction in one native program.
/// No bytes of the program are retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowTile {
    code: u64,
    branch: usize,
}

fn tile_group(native: &NativeProgram) -> bool {
    native.stage == crate::HwStage::Cs
        && native.wave64
        && matches!(&native.io, crate::native::StageIo::Cs(cs) if cs.threads == [16, 16, 1])
}

/// The first 16 hex digits of the original container, the exact program
/// length and a digest of the reduction must agree. The GPU cache supplies
/// BLAKE3, which it already uses for the container.
pub fn shadow_tile_for(
    container: &[u8],
    hash: &str,
    fingerprint: impl FnOnce(&[u8]) -> [u8; 8],
) -> Option<ShadowTile> {
    let (len, at) = match hash {
        "0c028454b58543f0" => (2560, 0x6D0),
        "eab96ed5d1684967" => (2624, 0x704),
        _ => return None,
    };
    let native = super::native_of(container).ok()?;
    tile_proof(&native, len, at, TILE_SECTION, fingerprint)
}

fn tile_proof(
    native: &NativeProgram,
    len: usize,
    at: usize,
    section: u64,
    fingerprint: impl FnOnce(&[u8]) -> [u8; 8],
) -> Option<ShadowTile> {
    if !tile_group(native) || native.code.len() != len {
        return None;
    }
    let words = native.code.get(at..)?.get(..4 * TILE_WORDS)?;
    // s_cbranch_scc1 whose fall-through reaches the two reductions,
    // with a taken target at the last word of the checked section.
    let jump = 0xBF85_0000u32 | (TILE_WORDS - TILE_SKIP - 2) as u32;
    if words[4 * TILE_SKIP..4 * (TILE_SKIP + 1)] != jump.to_le_bytes()
        || fingerprint(words) != section.to_be_bytes()
    {
        return None;
    }
    Some(ShadowTile { code: fnv(&native.code), branch: at + 4 * TILE_SKIP })
}

impl ShadowTile {
    /// Recheck the decoded program before changing the translator's copy.
    /// A proof for a different program or an already changed copy is inert.
    pub(super) fn apply(self, native: &mut NativeProgram) -> bool {
        if !tile_group(native) || self.code != fnv(&native.code) {
            return false;
        }
        let Some(word) = native.code.get_mut(self.branch..).and_then(|b| b.get_mut(..4)) else {
            return false;
        };
        word.copy_from_slice(&S_NOP.to_le_bytes());
        true
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// The words written into `native`'s code (0: not the program, left as it is).
pub(super) fn apply(native: &mut NativeProgram, fog: bool, water: bool) -> usize {
    let mut written = 0;
    if fog {
        written += patch(&mut native.code, &FOG_CODE);
    }
    if water {
        written += patch(&mut native.code, &WATER_CODE);
    }
    written
}

fn patch(code: &mut [u8], fixes: &[Code]) -> usize {
    if !fixes.iter().any(|c| c.len == code.len()) {
        return 0;
    }
    let (len, key) = (code.len(), fnv(code));
    let mut written = 0;
    for c in fixes.iter().filter(|c| (c.len, c.fnv) == (len, key)) {
        for (at, word) in (c.from..).step_by(4).zip(c.words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
            written += 1;
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_tile_changes_only_the_reduction_skip_of_a_verified_wave64_group() {
        use crate::native::{ComputeIo, StageIo};
        let start = 4;
        let jump = 0xBF85_0000u32 | (TILE_WORDS - TILE_SKIP - 2) as u32;
        let mut words = vec![S_NOP; TILE_WORDS + 2];
        words[1 + TILE_SKIP] = jump;
        words[TILE_WORDS] = jump;
        let native = NativeProgram {
            stage: crate::HwStage::Cs,
            wave64: true,
            vgprs: 1,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [16, 16, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        // Synthetic words and a synthetic fingerprint, never a game input.
        let len = native.code.len();
        let section = fnv(&native.code[start..start + 4 * TILE_WORDS]);
        let proof = |p: &NativeProgram| tile_proof(p, len, start, section, |words| fnv(words).to_be_bytes());
        let tile = proof(&native).expect("matching layout");
        for i in 0..TILE_WORDS {
            let mut changed = native.clone();
            changed.code[start + i * 4] ^= 1;
            assert!(proof(&changed).is_none());
            assert!(!tile.apply(&mut changed));
        }
        for bad in [
            NativeProgram { wave64: false, ..native.clone() },
            NativeProgram { stage: crate::HwStage::Ps, ..native.clone() },
            NativeProgram { io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [32, 8, 1] }), ..native.clone() },
            NativeProgram { code: vec![0; 8], ..native.clone() },
        ] {
            assert!(proof(&bad).is_none());
        }
        for wrong in [jump - 1, jump ^ (1 << 16)] {
            let mut changed = native.clone();
            changed.code[tile.branch..tile.branch + 4].copy_from_slice(&wrong.to_le_bytes());
            assert!(tile_proof(&changed, len, start, section, |_| section.to_be_bytes()).is_none());
        }
        let mut changed = native.clone();
        assert!(tile.apply(&mut changed));
        assert!(!tile.apply(&mut changed));
        words[1 + TILE_SKIP] = S_NOP;
        assert_eq!(changed.code, words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
        assert!(shadow_tile_for(b"synthetic", "unlisted", |_| unreachable!()).is_none());
        assert!(shadow_tile_for(b"synthetic", "0c028454b58543f0", |_| unreachable!()).is_none());

        let base = super::super::Options {
            host_wave32: true,
            halves_exchange: true,
            shadow_tile: Some(tile),
            ..Default::default()
        };
        assert_eq!(base.split_shadow_tile(), Some(tile));
        for other in [
            super::super::Options { host_wave32: false, ..base },
            super::super::Options { halves_exchange: false, ..base },
            super::super::Options { lane_pairs: true, ..base },
            super::super::Options { mesh_pull: true, ..base },
            super::super::Options { thread_counts: true, ..base },
        ] {
            assert_eq!(other.split_shadow_tile(), None);
        }
    }

    #[test]
    fn the_fog_fix_keeps_the_exit_and_the_table_after_the_code_in_place() {
        // Its stretches lie apart and before 0x7b4, where its branches land.
        let ends: Vec<(usize, usize)> = FOG_CODE.iter().map(|c| (c.from, c.from + 4 * c.words.len())).collect();
        assert!(ends.windows(2).all(|w| w[0].1 <= w[1].0), "{ends:x?}");
        assert!(ends.iter().all(|&(from, to)| from % 4 == 0 && to <= 0x7b4 && to <= FOG.0));
        // s_cbranch_execz simm16 jumps to pc + 4 + 4 * simm16.
        assert_eq!((0x708 + 4 + 4 * 0x2A, 0x758 + 4 + 4 * 0x16), (0x7b4, 0x7b4));
        assert!(fog_fix_for("022eb4531da1421b0000") && !fog_fix_for("9a33a94e28209a2f"));
    }

    #[test]
    fn only_a_bit_set_in_a_2d_picture_counts() {
        // image_atomic_or v3, v[1:2], s[0:7] dim:2D unorm, and with its address in scattered registers.
        assert!(sets_a_bit_word(0xF064_1108) && sets_a_bit_word(0xF064_110A));
        for (w, what) in [
            (0xF064_1110u32, "3D"),
            (0xF064_1128, "2D array"),
            (0xF064_3108, "its old value read"),
            (0xF064_1308, "64 bits"),
            (0xF054_1108, "umin"),
            (0xF05C_1108, "umax"),
            (0xF000_1F08, "a load"),
            (0xF064_1109, "opcode bit 7"),
        ] {
            assert!(!sets_a_bit_word(w), "{what}");
        }
        assert!(sets_a_bit("or", 2, false, false));
        assert!(!sets_a_bit("or", 2, true, false) && !sets_a_bit("or", 2, false, true));
        assert!(!sets_a_bit("or", 4, false, false) && !sets_a_bit("umax", 2, false, false));
        assert!(!sets_bits_in_pictures(&[]) && !sets_bits_in_pictures(&crate::dxbc::build(&[])));
    }

    #[test]
    fn the_water_stretches_fit_their_programs_and_do_not_overlap() {
        for (n, c) in WATER_CODE.iter().enumerate() {
            let to = c.from + 4 * c.words.len();
            assert!(c.from % 4 == 0 && to <= c.len, "{:#x}..{to:#x}", c.from);
            for d in WATER_CODE[n + 1..].iter().filter(|d| (d.len, d.fnv) == (c.len, c.fnv)) {
                assert!(to <= d.from || d.from + 4 * d.words.len() <= c.from, "{:#x} {:#x}", c.from, d.from);
            }
        }
        // The stretches end where the title's code goes on.
        let ends = |p: (usize, u64)| WATER_CODE.iter().filter(|c| (c.len, c.fnv) == p)
            .map(|c| c.from + 4 * c.words.len()).collect::<Vec<_>>();
        assert_eq!(ends(RESOLVE_TILES), [0x1dc]);
        assert_eq!(ends(GENERATE_TILES), [0x700, 0x76c]);
        assert_eq!(ends(LOCAL_LIGHTS), [0x23c, 0x3044]);
        // s_branch simm16 jumps to pc + 4 + 4 * simm16: the last word of the stretch.
        assert_eq!(0x3034 + 4 + 4 * 2, 0x3040);
        assert!(WATER_FALLBACK_LOADS.iter().all(|o| o % 4 == 0 && *o < WATER_RESOLVE.0));
        assert!(water_fix_for("24abbd85477b8da6ffff") && !water_fix_for(FOG_PROGRAM));
        assert!(!is_water_resolve(&[0; 16]) && !is_water_resolve(&vec![0; WATER_RESOLVE.0]));
    }

    /// The title's own programs, from a cache of its containers by BLAKE3
    /// (`VICTORY_TEST_CONTAINERS=<dir>`, `<dir>/<2 hex>/<64 hex>.bin`; none
    /// is part of this repository): every fix finds its program, and what it
    /// is not for translates to the same bytes.
    #[test]
    #[ignore = "needs VICTORY_TEST_CONTAINERS, the title's own containers"]
    fn the_fixes_change_the_titles_programs_and_no_others() {
        use crate::emit::{Options, translate_with};
        let dir = std::env::var("VICTORY_TEST_CONTAINERS").expect("VICTORY_TEST_CONTAINERS");
        // `None`: a cache holds only what was met in the game.
        let find = |hash: &str| {
            let sub = std::path::Path::new(&dir).join(&hash[..2]);
            let file = std::fs::read_dir(&sub).ok()?.flatten()
                .find(|f| f.file_name().to_string_lossy().starts_with(hash))?;
            std::fs::read(file.path()).ok()
        };
        let native = |bytes: &[u8]| {
            let c = crate::dxbc::Container::parse(bytes).unwrap();
            let part = c.part(crate::dxbc::FourCC::DXIL).or(c.part(crate::dxbc::FourCC::ACCC)).unwrap();
            crate::native_programs(part.data).unwrap().into_iter()
                .find(|p| WATER_CODE.iter().chain(&FOG_CODE).any(|c| c.len == p.code.len()) || p.code.len() == WATER_RESOLVE.0)
        };
        // Words written into each program's code, and whether it is the resolve.
        let programs = [
            ("9a33a94e28209a2f", 0, true),
            ("5dc3b25986622949", 1, false),
            ("6f225b641c5b0708", 6, false),
            ("6871d6e4b3ac9a10", 2, false),
            ("a10179ab7eda0dc3", 2, false),
            ("24abbd85477b8da6", 14, false),
            ("1aa247ed3653b616", 30, false),
            (FOG_PROGRAM, 0, false),
        ];
        let off = Options::default();
        let checked: Vec<&str> = std::thread::scope(|scope| {
            let check = |(hash, words, resolve): (&'static str, usize, bool)| {
                let Some(bytes) = find(hash) else {
                    println!("{hash}: NOT CHECKED, not in this cache");
                    return None;
                };
                let mut n = native(&bytes).unwrap_or_else(|| panic!("{hash}: another build of the program"));
                assert_eq!(is_water_resolve(&n.code), resolve, "{hash}");
                assert_eq!(apply(&mut n, false, true), words, "{hash}");
                let made = |o| translate_with(&bytes, o).unwrap_or_else(|e| panic!("{hash}: {e:?}")).dxil;
                let (without, with) = (made(off), made(Options { water_fix: true, ..off }));
                assert_eq!(without == with, hash == FOG_PROGRAM, "{hash}: changed exactly where it is a water program");
                println!("{hash}: {words} words, {} -> {} bytes of DXIL", without.len(), with.len());
                Some(hash)
            };
            let all: Vec<_> = programs.map(|p| scope.spawn(move || check(p))).into_iter().collect();
            all.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        // The resolve, a tile program and one that is not the water's at least.
        for hash in [programs[0].0, programs[1].0, FOG_PROGRAM] {
            assert!(checked.contains(&hash), "{hash} is not in {dir}");
        }
    }

    #[test]
    fn only_the_program_named_is_changed() {
        let mut code: Vec<u8> = (0..64).collect();
        let was = code.clone();
        let fix = |fnv| [Code { len: 64, fnv, from: 8, words: &[0x1122_3344, 0x5566_7788] }];
        assert_eq!(patch(&mut code, &fix(fnv(&was) ^ 1)), 0, "another build of it");
        assert_eq!(patch(&mut code, &FOG_CODE), 0, "another program");
        assert_eq!(code, was);
        assert_eq!(patch(&mut code, &fix(fnv(&was))), 2);
        assert_eq!(code[8..16], [0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55]);
        assert_eq!((&code[..8], &code[16..]), (&was[..8], &was[16..]));
    }
}
