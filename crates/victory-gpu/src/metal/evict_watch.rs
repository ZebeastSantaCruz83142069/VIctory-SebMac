//! mac: textures the GPU wrote that `texture::evict_unused` evicts, and what
//! becomes of their memory (`VICTORY_METAL_EVICT_WATCH=1`, off by default; log
//! only, it changes nothing). `evict_unused` spares render targets (`target`)
//! but not a texture the GPU wrote otherwise (`gpu_written`: a copy into it, a
//! pass or UAV over a resource placed on it). Once evicted, the next resource
//! at the same memory and shape gets a new texture, made as `gpu_written =
//! false`, that is filled from title memory, where the GPU's texels never
//! were. A line every 5 s: textures evicted, and of them GPU-written ones;
//! those whose memory and shape came back as a new texture (and how many
//! frames later); and those of them filled from title memory, with the size
//! and format of each kind.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::resource::MemoryKey;

/// A texture's key in `texture::TEXTURES`.
pub(crate) type Key = (MemoryKey, u64);

/// What the line says of a texture.
#[derive(Clone, Copy)]
pub(crate) struct Info {
    pub(crate) bytes: u64,
    /// `MTLPixelFormat`.
    pub(crate) format: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth_or_layers: u32,
    pub(crate) mips: u32,
    /// The frame it was evicted in.
    pub(crate) frame: u64,
}

/// Whether `VICTORY_METAL_EVICT_WATCH=1` (read once; said once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_EVICT_WATCH");
        if on {
            tracing::info!(
                "VICTORY_METAL_EVICT_WATCH=1: textures the GPU wrote that are evicted, remade at the same memory and filled from title memory, a line every 5 s (counts only)"
            );
        }
        on
    })
}

/// Evicted GPU-written textures whose memory and shape have not come back.
static EVICTED: Mutex<Option<HashMap<Key, Info>>> = Mutex::new(None);
/// Their new textures, by handle, until the first fill from title memory.
static REMADE: Mutex<Option<HashMap<u64, Info>>> = Mutex::new(None);
static REMADE_WAITING: AtomicUsize = AtomicUsize::new(0);
/// Most kept in [`EVICTED`] (the rest counted as dropped).
const KEEP: usize = 1 << 16;

/// Counts of the window: evicted (all), evicted GPU-written, remade, filled,
/// dropped; each `[n, bytes]`.
static COUNTS: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];
const EVICTED_ALL: usize = 0;
const EVICTED_WRITTEN: usize = 1;
const REMADE_N: usize = 2;
const FILLED: usize = 3;
const DROPPED: usize = 4;

/// The window's kinds (format, width, height, layers, mips) of evicted
/// GPU-written, remade and filled textures: `[n, bytes]` each; and the frames
/// from an eviction to its remake.
#[derive(Default)]
struct Kinds {
    written: HashMap<(u64, u32, u32, u32, u32), [u64; 2]>,
    remade: HashMap<(u64, u32, u32, u32, u32), [u64; 2]>,
    filled: HashMap<(u64, u32, u32, u32, u32), [u64; 2]>,
    after: Vec<u64>,
}
static KINDS: Mutex<Option<Kinds>> = Mutex::new(None);

fn kind(i: &Info) -> (u64, u32, u32, u32, u32) {
    (i.format, i.width, i.height, i.depth_or_layers, i.mips)
}

fn add(c: usize, bytes: u64) {
    COUNTS[c][0].fetch_add(1, Relaxed);
    COUNTS[c][1].fetch_add(bytes, Relaxed);
}

fn kinds<R>(f: impl FnOnce(&mut Kinds) -> R) -> R {
    f(KINDS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Kinds::default))
}

/// `evict_unused` took `key` out of the textures; `gpu_written` as it was.
pub(crate) fn evicted(key: Key, gpu_written: bool, info: Info) {
    add(EVICTED_ALL, info.bytes);
    if !gpu_written {
        return;
    }
    add(EVICTED_WRITTEN, info.bytes);
    kinds(|k| k.written.entry(kind(&info)).or_default().iter_mut().zip([1, info.bytes]).for_each(|(a, b)| *a += b));
    let mut ev = EVICTED.lock().unwrap_or_else(|e| e.into_inner());
    let ev = ev.get_or_insert_with(HashMap::new);
    if ev.len() >= KEEP && !ev.contains_key(&key) {
        add(DROPPED, info.bytes);
        return;
    }
    ev.insert(key, info);
}

/// A new texture (`handle`) went into the textures at `key` in `frame`.
pub(crate) fn made(key: Key, handle: u64, frame: u64, info: Info) {
    let was = {
        let mut ev = EVICTED.lock().unwrap_or_else(|e| e.into_inner());
        match ev.as_mut() {
            Some(ev) if !ev.is_empty() => ev.remove(&key),
            _ => None,
        }
    };
    let Some(was) = was else { return };
    add(REMADE_N, info.bytes);
    kinds(|k| {
        k.remade.entry(kind(&info)).or_default().iter_mut().zip([1, info.bytes]).for_each(|(a, b)| *a += b);
        k.after.push(frame.saturating_sub(was.frame));
    });
    REMADE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(handle, info);
    REMADE_WAITING.fetch_add(1, Relaxed);
}

/// The texture `handle` is about to be filled from title memory.
pub(crate) fn filling(handle: u64) {
    if REMADE_WAITING.load(Relaxed) == 0 {
        return;
    }
    let Some(info) = REMADE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&handle)) else {
        return;
    };
    REMADE_WAITING.fetch_sub(1, Relaxed);
    add(FILLED, info.bytes);
    kinds(|k| k.filled.entry(kind(&info)).or_default().iter_mut().zip([1, info.bytes]).for_each(|(a, b)| *a += b));
}

/// The kinds most bytes went to, as "format WxHxL mN xcount".
fn top(m: &HashMap<(u64, u32, u32, u32, u32), [u64; 2]>) -> String {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by_key(|(_, c)| std::cmp::Reverse(c[1]));
    let s: Vec<String> = v
        .iter()
        .take(4)
        .map(|((f, w, h, l, mips), c)| format!("fmt {f} {w}x{h}x{l} m{mips} x{} ({:.1} MiB)", c[0], c[1] as f64 / 1048576.0))
        .collect();
    if s.is_empty() { "-".into() } else { s.join(", ") }
}

/// Every 5 s, the line (called from `evict_unused`'s caller each time it runs).
pub(crate) fn report() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let Ok(mut last) = LAST.try_lock() else { return };
        let since = *last.get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Some(Instant::now());
    }
    let c: Vec<[u64; 2]> = COUNTS.iter().map(|c| [c[0].swap(0, Relaxed), c[1].swap(0, Relaxed)]).collect();
    let k = kinds(std::mem::take);
    let waiting = EVICTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len);
    let mut after = k.after;
    after.sort_unstable();
    let after = if after.is_empty() {
        "-".to_string()
    } else {
        format!("{}/{}/{}", after[0], after[after.len() / 2], after[after.len() - 1])
    };
    let mib = |b: u64| b as f64 / 1048576.0;
    tracing::info!(
        "metal evict watch (5 s): evicted {} ({:.1} MiB), of them GPU-written {} ({:.1} MiB: {}); remade at the same memory and shape {} ({:.1} MiB, frames after the eviction min/median/max {after}: {}); filled from title memory {} ({:.1} MiB: {}); GPU-written evicted not remade yet {waiting}, remade not filled yet {}, dropped {}",
        c[EVICTED_ALL][0],
        mib(c[EVICTED_ALL][1]),
        c[EVICTED_WRITTEN][0],
        mib(c[EVICTED_WRITTEN][1]),
        top(&k.written),
        c[REMADE_N][0],
        mib(c[REMADE_N][1]),
        top(&k.remade),
        c[FILLED][0],
        mib(c[FILLED][1]),
        top(&k.filled),
        REMADE_WAITING.load(Relaxed),
        c[DROPPED][0],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_kind_is_the_one_with_most_bytes() {
        let mut m = HashMap::new();
        m.insert((70, 64, 64, 1, 1), [3, 3 << 20]);
        m.insert((80, 512, 512, 1, 10), [1, 8 << 20]);
        assert!(top(&m).starts_with("fmt 80 512x512x1 m10 x1"));
        assert_eq!(top(&HashMap::new()), "-");
    }
}
