//! mac: `VICTORY_MASK_COUNT=1` (off by default), log only.
//!
//! Newer lists' method 0x470 `(u64)` is the title's per-draw sample mask:
//! 16 bits for each pixel of a 2x2 quad (pixel i = bits 16i..16i+15), full =
//! all ones; the title uses 25/50/75 % masks in complementary pairs for its
//! dithered level-of-detail crossfades (`notes/borrow-sweep.md`, "Method
//! 0x470 mask count"). Metal can apply it with VICTORY_LOD_MASK_PS. With the switch on, each
//! list's current mask is tracked (full again at its creation and each
//! reset; the title's state flush sets it, and nothing says it carries over
//! from one list to the next), and each draw recorded is counted under it.
//! At each backend's frame line (every 5 s: the D3D12 host's or Metal's)
//! one line says, per presented frame: the
//! 0x470 calls and their values, the draws under each value, the draws under
//! non-full masks and the pipelines (pixel and vertex or mesh shader hashes)
//! with the most of those. Draws a list records before its first 0x470 are
//! counted as full and also on their own, in case the title's mask does carry
//! over. Nothing else changes; off, each hook is one cached load.
//!
//! Draws are what the title records: direct, indexed and mesh draws, and an
//! indirect execution of a draw or mesh signature as one.

// Draws reach it from the Windows build's lists (the D3D12 host's and Metal's).
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::object::This;

const NAME: &str = "VICTORY_MASK_COUNT";

/// The mask that keeps every sample.
pub(crate) const FULL: u64 = u64::MAX;

/// `VICTORY_LOD_MASK_ALL=1` (off by default): every single-sample draw obeys
/// the mask, not only those whose pixel program `VICTORY_LOD_MASK_PS` names.
/// A pipeline's variant for such draws is made the first time one needs it
/// (`crate::pipeline::lod_pipeline`), by threads below the title's; until
/// then the draw is whole, as before. After WinMac pull request 522.
pub(crate) fn all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_LOD_MASK_ALL");
        if on {
            tracing::info!(
                "VICTORY_LOD_MASK_ALL=1: every draw under a sample mask obeys it, once its pipeline's variant for that is made"
            );
        }
        on
    })
}

/// Partial-mask binding decisions since the last frame line. A compiled variant
/// can still be unusable for the geometry program or a rectangle draw.
static UNDER_MASK: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    Ready,
    Pending,
    Refused,
    Geometry,
    Rectangle,
}

fn binding(variant: Option<(bool, bool)>, geometry: bool, rect: bool, refused: bool) -> Binding {
    match variant {
        None if refused => Binding::Refused,
        None => Binding::Pending,
        Some((has_geometry, _)) if has_geometry != geometry => Binding::Geometry,
        Some((_, false)) if rect => Binding::Rectangle,
        Some(_) => Binding::Ready,
    }
}

/// Count and return the same decision. This measures bindings, before any
/// later recording failure, and excludes draws discarded by an empty mask.
pub(crate) fn drawn(variant: Option<(bool, bool)>, geometry: bool, rect: bool, refused: bool) -> Binding {
    let choice = binding(variant, geometry, rect, refused);
    UNDER_MASK[choice as usize].fetch_add(1, Ordering::Relaxed);
    choice
}

/// Only the pixel programs observed in LOD transitions get a different
/// translation. Keep all other pipelines, including screen passes, intact.
fn pixel_programs() -> &'static std::collections::HashSet<u64> {
    static SET: OnceLock<std::collections::HashSet<u64>> = OnceLock::new();
    SET.get_or_init(|| {
        std::env::var("VICTORY_LOD_MASK_PS").unwrap_or_default().split(',')
            .filter(|s| s.len() == 16)
            .filter_map(|s| u64::from_str_radix(s, 16).ok()).filter(|&h| h != 0).collect()
    })
}

pub(crate) fn enabled() -> bool {
    all() || !pixel_programs().is_empty()
}

/// Whether `VICTORY_LOD_MASK_PS` names the pixel program: its pipelines'
/// variants are made with them.
pub(crate) fn selected(hash: &str) -> bool {
    u64::from_str_radix(hash, 16).is_ok_and(|h| pixel_programs().contains(&h))
}

pub(crate) fn covers(container: &[u8]) -> bool {
    all() || enabled() && pixel_programs().contains(&u64::from_be_bytes(blake3::hash(container).as_bytes()[..8].try_into().unwrap()))
}

/// Only whole-pixel masks on single-sample surfaces. Leave exotic sample
/// patterns untouched until there is per-sample coverage support.
pub(crate) fn quad(mask: u64) -> u32 {
    let mut bits = 0;
    for i in 0..4 {
        match (mask >> (i * 16)) & 0xffff {
            0 => (),
            0xffff => bits |= 1 << i,
            _ => return 15,
        }
    }
    bits
}

/// Pipelines named in a line.
const TOP: usize = 10;

/// Whether the switch is on, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on(NAME);
        if on {
            tracing::info!(
                "{NAME}=1: list method 0x470 (the sample mask) and the draws under each mask are counted \
                 and logged at each frame line; nothing else changes"
            );
        }
        on
    })
}

/// A pipeline's (pixel, vertex or mesh) shader hashes, 0 for none.
type ShaderHashes = (u64, u64);

/// A list as the counter sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Track {
    /// The last 0x470 value since the list's start; `None` before its first.
    mask: Option<u64>,
    /// The bound pipeline's shader hashes, taken when it was bound (the
    /// title may release it while the list still records; the WinMac
    /// port's #77, GPL-3.0).
    shaders: ShaderHashes,
}

/// The counts since the last line.
#[derive(Default, Debug)]
struct Window {
    /// Per mask value: the 0x470 calls with it and the draws recorded under
    /// it (a list's draws before its first 0x470 under [`FULL`]).
    masks: HashMap<u64, [u64; 2]>,
    /// All draws recorded.
    draws: u64,
    /// Draws before their list's first 0x470.
    unset: u64,
    /// Draws under a non-full mask.
    masked: u64,
    /// Per (pixel, vertex or mesh) shader hash, 0 for none: draws under a
    /// non-full mask.
    pipelines: HashMap<(u64, u64), u64>,
}

impl Window {
    fn call(&mut self, mask: u64) {
        self.masks.entry(mask).or_default()[0] += 1;
    }

    /// A draw under `mask` by a pipeline of `shaders`; only draws under a
    /// non-full mask are counted by pipeline.
    fn draw(&mut self, mask: Option<u64>, shaders: ShaderHashes) {
        self.draws += 1;
        if mask.is_none() {
            self.unset += 1;
        }
        let mask = mask.unwrap_or(FULL);
        self.masks.entry(mask).or_default()[1] += 1;
        if mask != FULL {
            self.masked += 1;
            *self.pipelines.entry(shaders).or_default() += 1;
        }
    }

    /// The line's text, with every count per frame over `frames` frames.
    fn line(&self, frames: f64) -> String {
        let frames = frames.max(1.0);
        let per = |n: u64| n as f64 / frames;
        let calls: u64 = self.masks.values().map(|[c, _]| c).sum();
        let called = self.masks.values().filter(|[c, _]| *c > 0).count();
        // Most calls first, then most draws, then by value: a stable order.
        let mut masks: Vec<(&u64, &[u64; 2])> = self.masks.iter().collect();
        masks.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let masks = masks
            .iter()
            .map(|(m, [c, d])| format!("{m:#018x} {:.1} calls {:.1} draws", per(*c), per(*d)))
            .collect::<Vec<_>>()
            .join("; ");
        let mut pipelines: Vec<(&(u64, u64), &u64)> = self.pipelines.iter().collect();
        pipelines.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let hash = |h: u64| {
            if h == 0 {
                "-".to_owned()
            } else {
                format!("{h:016x}")
            }
        };
        let top = pipelines
            .iter()
            .take(TOP)
            .map(|((ps, vs), n)| format!("{}/{} {:.1}", hash(*ps), hash(*vs), per(**n)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{NAME}: 0x470 {:.1} calls/frame, {called} values ({masks}); {:.1} of {:.1} draws/frame \
             under non-full masks, {:.1} before their list's first 0x470; {} pipelines, top PS/VS by \
             draws/frame under non-full masks: {top}",
            per(calls),
            per(self.masked),
            per(self.draws),
            per(self.unset),
            self.pipelines.len(),
        )
    }
}

#[derive(Default)]
struct Counter {
    lists: HashMap<usize, Track>,
    window: Window,
}

fn with(f: impl FnOnce(&mut Counter)) {
    static COUNTER: Mutex<Option<Counter>> = Mutex::new(None);
    let mut counter = COUNTER.lock().unwrap_or_else(|e| e.into_inner());
    f(counter.get_or_insert_with(Counter::default));
}

impl Counter {
    fn reset(&mut self, list: usize, shaders: ShaderHashes) {
        self.lists.insert(list, Track { mask: None, shaders });
    }

    fn pipeline(&mut self, list: usize, shaders: ShaderHashes) {
        self.lists.entry(list).or_default().shaders = shaders;
    }

    fn mask(&mut self, list: usize, mask: u64) {
        self.lists.entry(list).or_default().mask = Some(mask);
        self.window.call(mask);
    }

    /// A draw into `list`.
    fn draw(&mut self, list: usize) {
        let track = self.lists.get(&list).copied().unwrap_or_default();
        self.window.draw(track.mask, track.shaders);
    }
}

/// A list created or reset with `pipeline`: its mask is full again.
pub(crate) fn reset(list: This, pipeline: This) {
    let shaders = shaders(pipeline);
    with(|c| c.reset(list as usize, shaders));
}

/// `SetPipelineState`.
pub(crate) fn pipeline(list: This, pipeline: This) {
    let shaders = shaders(pipeline);
    with(|c| c.pipeline(list as usize, shaders));
}

/// Method 0x470.
pub(crate) fn mask(list: This, mask: u64) {
    with(|c| c.mask(list as usize, mask));
}

/// A draw recorded into `list`.
pub(crate) fn draw(list: This) {
    with(|c| c.draw(list as usize));
}

/// A pipeline's (pixel, vertex or mesh) shader hashes, 0 for none.
fn shaders(pipeline: This) -> ShaderHashes {
    let hash = |stages: &[&str]| {
        stages
            .iter()
            .find_map(|stage| crate::pipeline::stage_hash(pipeline, stage))
            .unwrap_or(0)
    };
    (hash(&["pixel"]), hash(&["vertex", "mesh"]))
}

/// The window's draws, draws before their list's first 0x470, draws under
/// non-full masks, and 0x470 calls (tests).
#[cfg(test)]
pub(crate) fn counts() -> [u64; 4] {
    let mut out = [0; 4];
    with(|c| {
        let w = &c.window;
        out = [w.draws, w.unset, w.masked, w.masks.values().map(|m| m[0]).sum()];
    });
    out
}

/// At the frame line: logs the window's line over `frames` presented frames
/// and starts the next; nothing while the switch is off. With
/// `VICTORY_LOD_MASK_ALL=1`, how many of the draws under a mask obeyed it.
pub(crate) fn log(frames: f64) {
    #[cfg(windows)]
    crate::pipeline::log_lod_history();
    let [ready, pending, refused, geometry, rectangle] = UNDER_MASK.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let fallback = pending + refused + geometry + rectangle;
    if all() && ready + fallback > 0 {
        let [obeyed, whole] = [ready, fallback].map(|n| n as f64 / frames.max(1.0));
        tracing::info!(
            ready, pending, refused, geometry, rectangle,
            "VICTORY_LOD_MASK_ALL: {obeyed:.1} draws/frame obeyed their sample mask, {whole:.1} were drawn whole"
        );
    }
    if !on() {
        return;
    }
    let mut window = Window::default();
    with(|c| std::mem::swap(&mut c.window, &mut window));
    tracing::info!("{}", window.line(frames));
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: u64 = 0xffff_0000_0000_ffff;
    const QUARTER: u64 = 0xffff;

    #[test]
    fn partial_mask_counts_only_compatible_bindings() {
        assert_eq!(binding(None, false, false, false), Binding::Pending);
        assert_eq!(binding(None, true, true, true), Binding::Refused);
        for geometry in [false, true] {
            for rect in [false, true] {
                for has_geometry in [false, true] {
                    for has_rect in [false, true] {
                        let choice = binding(Some((has_geometry, has_rect)), geometry, rect, false);
                        assert_eq!(choice == Binding::Ready, has_geometry == geometry && (!rect || has_rect));
                        assert_eq!(choice == Binding::Geometry, has_geometry != geometry);
                        assert_eq!(choice == Binding::Rectangle, has_geometry == geometry && rect && !has_rect);
                    }
                }
            }
        }
    }

    #[test]
    fn complementary_lod_masks_cover_each_pixel_once() {
        for bits in 0..16u32 {
            let mut mask = 0u64;
            for i in 0..4 {
                if bits & (1 << i) != 0 { mask |= 0xffffu64 << (16*i); }
            }
            assert_eq!(quad(mask), bits);
            assert_eq!(quad(mask) ^ quad(!mask), 15);
            assert_eq!(quad(mask) & quad(!mask), 0);
        }
        assert_eq!(quad(0xffff_0000_0000_ffff), 9);
        assert_eq!(quad(0x0000_0000_ffff_0000), 2);
        assert_eq!(quad(0x0012), 15);
    }

    #[test]
    fn draws_count_under_the_mask_set() {
        let mut w = Window::default();
        w.draw(None, (1, 2));
        w.call(HALF);
        w.draw(Some(HALF), (0xa, 0xb));
        w.draw(Some(HALF), (0xa, 0xb));
        w.draw(Some(QUARTER), (0xc, 0));
        w.call(FULL);
        w.draw(Some(FULL), (1, 2));
        assert!(!w.pipelines.contains_key(&(1, 2)), "full draws are not counted by pipeline");
        assert_eq!(w.draws, 5);
        assert_eq!(w.unset, 1);
        assert_eq!(w.masked, 3);
        assert_eq!(w.masks[&FULL], [1, 2]);
        assert_eq!(w.masks[&HALF], [1, 2]);
        assert_eq!(w.masks[&QUARTER], [0, 1]);
        assert_eq!(w.pipelines[&(0xa, 0xb)], 2);
        assert_eq!(w.pipelines[&(0xc, 0)], 1);
    }

    #[test]
    fn the_line_is_per_frame_and_ordered() {
        let mut w = Window::default();
        for _ in 0..4 {
            w.call(FULL);
        }
        w.call(HALF);
        w.call(HALF);
        for _ in 0..6 {
            w.draw(Some(HALF), (0xedc1cad8ffb79bc9, 0x58d926085fca4999));
        }
        w.draw(Some(HALF), (0x12, 0));
        w.draw(Some(FULL), (0, 0));
        assert_eq!(
            w.line(2.0),
            "VICTORY_MASK_COUNT: 0x470 3.0 calls/frame, 2 values (0xffffffffffffffff 2.0 calls 0.5 draws; \
             0xffff00000000ffff 1.0 calls 3.5 draws); 3.5 of 4.0 draws/frame under non-full masks, 0.0 \
             before their list's first 0x470; 2 pipelines, top PS/VS by draws/frame under non-full masks: \
             edc1cad8ffb79bc9/58d926085fca4999 3.0, 0000000000000012/- 0.5"
        );
    }

    #[test]
    fn at_most_ten_pipelines_and_ties_by_hash() {
        let mut w = Window::default();
        for ps in 1..=12u64 {
            w.draw(Some(HALF), (ps, 0));
        }
        w.draw(Some(HALF), (7, 0));
        let line = w.line(1.0);
        let top = line.split("masks: ").nth(1).unwrap();
        let named: Vec<&str> = top.split(", ").collect();
        assert_eq!(named.len(), TOP);
        assert_eq!(named[0], "0000000000000007/- 2.0");
        assert_eq!(named[1], "0000000000000001/- 1.0");
        assert!(line.contains("12 pipelines"));
    }

    #[test]
    fn an_empty_window_still_says_so() {
        assert_eq!(
            Window::default().line(0.0),
            "VICTORY_MASK_COUNT: 0x470 0.0 calls/frame, 0 values (); 0.0 of 0.0 draws/frame under \
             non-full masks, 0.0 before their list's first 0x470; 0 pipelines, top PS/VS by draws/frame \
             under non-full masks: "
        );
    }

    #[test]
    fn masks_are_per_list_and_full_again_after_a_reset() {
        let mut c = Counter::default();
        let (a, b) = (0x1000, 0x2000);
        c.reset(a, (5, 0));
        c.reset(b, (6, 0));
        c.mask(a, HALF);
        c.draw(a);
        c.draw(b);
        c.pipeline(a, (7, 0));
        c.draw(a);
        assert_eq!(c.window.masked, 2, "only list a's draws are masked");
        assert_eq!(c.window.unset, 1, "list b has no 0x470 yet");
        assert_eq!(c.window.pipelines[&(5, 0)], 1);
        assert_eq!(c.window.pipelines[&(7, 0)], 1);
        c.reset(a, (8, 0));
        c.draw(a);
        assert_eq!(c.window.masked, 2, "a reset list is full again");
        assert_eq!(c.window.unset, 2);
        // A list never seen (made before the counter): full, its pipeline unknown.
        c.mask(0x3000, QUARTER);
        c.draw(0x3000);
        assert_eq!(c.window.pipelines[&(0, 0)], 1);
    }
}
