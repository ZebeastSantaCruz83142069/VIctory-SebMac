//! Platform-level data formats, shared by every Xbox Series title.
//!
//! Each module is pure (bytes in, bytes out, no I/O): [`texture`] (the
//! GPU's tiled texture layouts and copies to and from linear rows),
//! [`pagetable`] (the title-memory page table the GPU's shaders look
//! addresses up in), [`extents`] (where the copies a submission flushed
//! sit in memory, so a byte window reaches only the copies that can
//! hold it), [`bcpack`] (BCPack texture decompression), [`xma`] (the XMA2
//! audio decoder) and [`zlib`] (the zlib streams of hardware decompression,
//! with `miniz_oxide` or libdeflate). Opus is decoded in `victory-hle`,
//! with `opus-pure`.

pub mod abc;
pub mod bcpack;
pub mod extents;
// macOS port: Scaleform UI movies and the AS3 bytecode they carry, for the
// PlayStation button prompts (`VICTORY_PROMPTS`); from vodka-macos e64c6ae.
pub mod gfx;
pub mod pagetable;
pub mod texture;
pub mod xma;
pub mod zlib;
