//! mac (`VICTORY_SOUND_SSE=1`, off by default): the Opus decoder with its
//! inverse transform written for SSE2.
//!
//! The files here are those of opus-pure 0.2.4 (BSD-3-Clause: `LICENSE`
//! beside this; <https://github.com/stephenberry/opus-pure>) that its decoder
//! needs, without its tests, its paths beginning at this module. Changed:
//! `celt/kiss_fft.rs` and `celt/mdct.rs` call [`celt::sse`], which is new, on
//! x86-64 and in the native ARM64 build (`crate::neon_sse`). Every step there is the crate's own, the same operations in the
//! same order, on several numbers at once: the sound is the same to the bit. In
//! the native build two of the crate's own NEON loops run as well
//! (`exp_rotation1`, `comb_filter_const`), their products and sums apart.
//! (The crate's fast ways want AVX, which a program under an ARM64 Wine is
//! not told of.)
//!
//! A copy as a module, not a crate of the workspace: the shader translator's
//! `SOURCE_HASH` takes in `Cargo.lock`, and with another lock file every
//! player's shader cache would be made again. The crate itself decodes
//! without the switch.
#![allow(dead_code, unexpected_cfgs, unsafe_op_in_unsafe_fn, unused_imports, unused_unsafe, unreachable_code, unused_variables)]
#![allow(clippy::all)]
#![allow(rustdoc::all)]

#[cfg(target_arch = "x86")]
pub(crate) use std::arch::x86 as x86_intrinsics;
#[cfg(target_arch = "x86_64")]
pub(crate) use std::arch::x86_64 as x86_intrinsics;

mod analysis;
mod analysis_data;
mod celt;
mod config;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod cpu_features;
mod decoder;
mod error;
mod packet;
mod range_coder;
mod repacketizer;
mod silk;
mod soft_clip;
mod toc;

pub(crate) use config::{Bandwidth, OpusMode};
pub(crate) use decoder::OpusDecoder;
pub(crate) use error::{Error, Result};
