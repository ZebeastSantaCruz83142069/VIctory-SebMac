//! mac: who holds the buffers `Metal::new_buffer` made (the buffer heap pool
//! takes every one of at most 32 MiB in whole 64 KiB, the bridge's
//! `make_buffer`), for the growth of the "buf heaps" use in long play (code 8
//! after about 27 minutes, `forja_logs/leak_faina_1214.md`): live buffers and
//! bytes by source, the pool's share of them, the typed-view shadows'
//! count, and the title's small physical-page allocations; a "buffer
//! sources" line every 5 s from [`super::memory::reap`]. Counting only and
//! always on: a map entry a buffer, a lookup a release.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::Handle;

/// Who asked for a buffer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    /// A physical-page section of the title's (`alias::MetalPhysicalHeap`).
    Section,
    /// A typed shader resource view's shadow (`descriptor::metal`).
    Shadow,
    /// A texture upload's staging piece (`metal::texture`).
    Staging,
    /// A texture read back (`texback`).
    Readback,
    /// A rectangle list's expansion (`list::metal`).
    Expand,
    /// A copy's temporary buffer and the other short ones of `list::metal`.
    Temp,
    /// Anything else (`Metal::new_buffer`, used by tests only now).
    #[cfg_attr(not(test), allow(dead_code))]
    Other,
}

const SOURCES: usize = 7;
const NAMES: [&str; SOURCES] = ["sections", "typed shadows", "staging", "readback", "rect expansion", "copy temps", "other"];

/// Whether the bridge puts a buffer of `len` bytes in its heap pool
/// (`make_buffer`: at most 32 MiB, whole 64 KiB).
fn pooled(len: u64) -> bool {
    len <= 32 << 20 && len.is_multiple_of(64 << 10)
}

/// Live buffers, live bytes, live bytes in the pool, made in all; by source.
static COUNTS: [[AtomicU64; 4]; SOURCES] = [const { [const { AtomicU64::new(0) }; 4] }; SOURCES];
type Live = HashMap<Handle, (Source, u64), crate::fast_keys::Keys>;
static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// The title's `XMemAllocatePhysicalPages` calls of at most 512 pages and
/// their pages, then all calls and their pages.
static PHYSICAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A buffer of `len` bytes made for `source`.
pub(crate) fn made(handle: Handle, len: u64, source: Source) {
    let c = &COUNTS[source as usize];
    c[0].fetch_add(1, Relaxed);
    c[1].fetch_add(len, Relaxed);
    if pooled(len) {
        c[2].fetch_add(len, Relaxed);
    }
    c[3].fetch_add(1, Relaxed);
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(handle, (source, len));
}

/// A handle let go: a buffer of ours, if [`made`] saw it.
pub(crate) fn released(handle: Handle) {
    let gone = LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&handle));
    if let Some((source, len)) = gone {
        let c = &COUNTS[source as usize];
        c[0].fetch_sub(1, Relaxed);
        c[1].fetch_sub(len, Relaxed);
        if pooled(len) {
            c[2].fetch_sub(len, Relaxed);
        }
    }
}

/// The title asked for `pages` physical pages (`victory_hle`'s `xmem`).
pub fn physical_allocation(pages: usize) {
    if pages <= 512 {
        PHYSICAL[0].fetch_add(1, Relaxed);
        PHYSICAL[1].fetch_add(pages as u64, Relaxed);
    }
    PHYSICAL[2].fetch_add(1, Relaxed);
    PHYSICAL[3].fetch_add(pages as u64, Relaxed);
}

/// The "buffer sources" line, at most every 5 s (called once a frame).
pub(crate) fn maybe_log() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed().as_secs() < 5) {
            return;
        }
        *last = Some(Instant::now());
    }
    let mib = |b: u64| b as f64 / 1048576.0;
    let mut parts = Vec::with_capacity(SOURCES);
    for (name, c) in NAMES.iter().zip(&COUNTS) {
        parts.push(format!(
            "{name} {} live ({:.1} MiB, {:.1} in the pool; {} made)",
            c[0].load(Relaxed),
            mib(c[1].load(Relaxed)),
            mib(c[2].load(Relaxed)),
            c[3].load(Relaxed)
        ));
    }
    tracing::info!(
        "buffer sources (new_buffer, live now): {}; typed shadows in the cache {}; the title's physical-page \
         allocations of at most 512 pages {} ({} pages), all {} ({} pages)",
        parts.join(", "),
        crate::descriptor::metal::shadow_typed_count(),
        PHYSICAL[0].load(Relaxed),
        PHYSICAL[1].load(Relaxed),
        PHYSICAL[2].load(Relaxed),
        PHYSICAL[3].load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_rule_matches_the_bridge() {
        assert!(pooled(64 << 10));
        assert!(pooled(32 << 20));
        assert!(!pooled((32 << 20) + (64 << 10)));
        assert!(!pooled(4096));
    }

    /// (The counts are the process's, and other tests make and release
    /// buffers of this source meanwhile: a buffer of 64 KiB made between two
    /// readings failed this test in one run of five of the tests under
    /// "metal::", 14 Dec 2026. So the balance is looked for in a moment when
    /// nobody else changes the count, of many tries; a count that a made
    /// buffer does not raise by its bytes, or that a release, or a second
    /// one, leaves off, never balances.)
    #[test]
    fn made_and_released_balance() {
        let h: Handle = 0xdead_0001;
        let bytes = || COUNTS[Source::Other as usize][1].load(Relaxed);
        let balanced = (0..1000).any(|_| {
            let before = bytes();
            made(h, 128 << 10, Source::Other);
            let with = bytes();
            released(h);
            released(h);
            let after = bytes();
            let quiet = with == before + (128 << 10) && after == before;
            if !quiet {
                std::thread::yield_now();
            }
            quiet
        });
        assert!(balanced, "made and released never balanced in 1000 tries");
        assert!(!LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&h)));
    }
}
