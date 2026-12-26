//! mac (`VICTORY_METAL_R8_ATOMICS=1`, off by default): R8Uint textures the
//! title's programs write are kept as R32Uint.
//!
//! D3D12.X allows a 32-bit atomic operation on a texture of 8 bits a texel;
//! Metal has them for R32Uint only and says nothing: on an M1 Max one on an
//! R8Uint texture loses most of its bits and writes past the texture's end,
//! into whatever lies there. The title's transparent things mark a 320x180
//! mask so in every frame. (The finding and the way out, a texture of 32 bits
//! with everything translated on its way in and out, are of the
//! vodka-macos project's issue #53; its code was not published, none is used.)
//!
//! Only a texture with all of these ([`wanted`]): R8_UINT, two dimensions,
//! one layer, one level, one sample, unordered access allowed. Such a texture
//! is never loaded from title memory (the GPU writes it).
//! What is translated:
//! - its views, shader's and target's ([`view_format`], in
//!   `MetalTexture::view` and the attachments of `crate::list::metal`): asked
//!   for as R8Uint they are R32Uint, which holds the same numbers. In any
//!   other format of the title's there is none: Metal stops the process on a
//!   view of another texel size. Such a view is refused, as an empty slot;
//! - its clears: to the low 8 bits, as the title's texture would keep.
//!
//! Not translated: copies between it and a texture or a buffer of 8 bits a
//! texel (one kept so too is copied as any), its way back into title memory
//! (`crate::texback`) and draws into it as a target (their pipeline has the
//! title's format). The copies and the way back are left out, the draws are
//! made. None was seen; each is counted and said ([`note`]), so that a run
//! tells whether one is needed. An `or` of bits above the eighth would stay
//! in the texture, where the title's loses them; the programs looked at set
//! the lowest two.

use super::format::mtl;
use crate::resource::ResourceDesc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// DXGI_FORMAT_R8_UINT.
const R8_UINT: u32 = 62;

#[cfg(test)]
thread_local! {
    /// The switch for the textures this thread makes, over the environment's.
    pub(crate) static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the switch is on.
fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.get() {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_METAL_R8_ATOMICS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_METAL_R8_ATOMICS=1: R8Uint textures the title's programs write (one level, one layer) are kept as R32Uint, which Metal's atomic operations need");
        }
        on
    })
}

/// Whether a texture of `desc` is to be R32Uint.
pub(super) fn wanted(desc: &ResourceDesc) -> bool {
    described(desc) && on()
}

fn described(desc: &ResourceDesc) -> bool {
    const TEXTURE_2D: u32 = 3;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    crate::resource::pc_format(desc.format) == R8_UINT
        && desc.dimension == TEXTURE_2D
        && desc.depth_or_array_size <= 1
        && crate::resource::mip_count(desc) == 1
        && desc.sample_count <= 1
        && desc.flags & UNORDERED != 0
        && desc.flags & DEPTH == 0
}

/// Whether a texture of Metal format `format` made for the title's
/// `console` format is one kept so. (Nothing else makes an R8_UINT
/// texture R32Uint.)
pub(crate) fn is(format: u64, console: u32) -> bool {
    format == mtl::R32_UINT && crate::resource::pc_format(console) == R8_UINT
}

/// The format of a view asked for in `asked` of a texture kept so; `None`:
/// there is no such view.
pub(crate) fn view_format(asked: u64) -> Option<u64> {
    if matches!(asked, mtl::R8_UINT | mtl::R32_UINT) {
        return Some(mtl::R32_UINT);
    }
    note(Left::View, asked, 0);
    None
}

/// One made, for the title's `desc`.
pub(super) fn made(desc: &ResourceDesc) {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let n = MADE.fetch_add(1, Relaxed) + 1;
    if n <= 32 || n.is_multiple_of(256) {
        tracing::info!(n, width = desc.width, height = desc.height, "metal: an R8Uint texture the title's programs write is kept as R32Uint (VICTORY_METAL_R8_ATOMICS)");
    }
}

/// What is not translated.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Left {
    /// A view in another format than R8Uint: refused.
    View,
    /// A copy with one of 8 bits a texel: left out.
    CopyTexture,
    /// A copy from a buffer: left out.
    CopyFromBuffer,
    /// A copy to a buffer: left out.
    CopyToBuffer,
    /// The way back into title memory: left out.
    Back,
    /// A pass with draws that has it as a target: made.
    Drawn,
}
const LEFT: usize = 6;

static COUNT: [AtomicU64; LEFT] = [const { AtomicU64::new(0) }; LEFT];

/// Counts and says one of what is not translated (the first 8 and every
/// 1024th of its kind); `a`, `b`: a view's format, else the texture's size.
pub(crate) fn note(what: Left, a: u64, b: u64) {
    let n = COUNT[what as usize].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_multiple_of(1024) {
        tracing::warn!(?what, n, a, b, "metal: not translated for an R8Uint texture kept as R32Uint (VICTORY_METAL_R8_ATOMICS)");
    }
}

/// How often `what` was met.
#[cfg(test)]
pub(crate) fn counted(what: Left) -> u64 {
    COUNT[what as usize].load(Relaxed)
}

/// A clear's colour as the title's 8 bits hold it.
pub(crate) fn clear_colour(colour: [f32; 4]) -> [f32; 4] {
    colour.map(|v| v.clamp(0.0, 255.0))
}

/// The same of a clear through an unordered view.
pub(crate) fn clear_words(words: [u32; 4]) -> [u32; 4] {
    words.map(|v| v & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mask's, a target programs write, but for what `change` does to it.
    fn mask(change: impl Fn(&mut ResourceDesc)) -> ResourceDesc {
        let texture = crate::resource::test_target_written(320, 180, R8_UINT);
        let (_, mut desc) = crate::resource::texture_memory(texture).expect("a texture");
        change(&mut desc);
        desc
    }

    #[test]
    fn only_a_plain_r8_uint_texture_programs_write_is_kept_wide() {
        assert!(described(&mask(|_| ())));
        assert!(described(&mask(|d| d.flags = 4)), "not a target");
        for (what, other) in [
            ("8 bits normalized", mask(|d| d.format = 61)),
            ("without a type", mask(|d| d.format = 60)),
            ("16 bits", mask(|d| d.format = 57)),
            ("no unordered access", mask(|d| d.flags = 1)),
            ("two layers", mask(|d| d.depth_or_array_size = 2)),
            ("two levels", mask(|d| d.mip_levels = 2)),
            ("all levels", mask(|d| d.mip_levels = 0)),
            ("four samples", mask(|d| d.sample_count = 4)),
            ("a volume", mask(|d| d.dimension = 4)),
        ] {
            assert!(!described(&other), "{what}");
        }
    }

    #[test]
    fn a_view_is_the_wide_one_or_none() {
        assert_eq!(view_format(mtl::R8_UINT), Some(mtl::R32_UINT));
        assert_eq!(view_format(mtl::R32_UINT), Some(mtl::R32_UINT));
        assert_eq!(view_format(crate::metal::format::pixel(61)), None, "R8_UNORM: Metal stops the process on it");
        assert!(is(mtl::R32_UINT, R8_UINT));
        assert!(!is(mtl::R32_UINT, 42) && !is(mtl::R8_UINT, R8_UINT));
        assert_eq!(clear_colour([0.0, 300.0, -1.0, f32::INFINITY]), [0.0, 255.0, 0.0, 255.0]);
        assert_eq!(clear_words([0, 0x155, 255, u32::MAX]), [0, 0x55, 255, 255]);
    }
}
