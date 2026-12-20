//! mac: `VICTORY_METAL_DIRTY_WHY=1` (off by default, log only): why the
//! pages a texture's look takes were marked written, and whether the bytes
//! of the texture itself changed.
//!
//! In the owner's drives of 14 December 61-62 % of the looks at textures
//! with written pages found the texture's bytes the same ("looks that
//! planned nothing" of "metal streaming split"): about 280 looks a frame,
//! each read and hashed. A page is a 64 KiB block of the write watch
//! (`crate::watch::PAGE`) and is marked by whatever wrote any byte of it:
//! the title's own store (a fault), a write we or the kernel make and say
//! beforehand (`crate::watch::writing`: file reads, DirectStorage), a remap,
//! a new mapping, shaders, or a write at another address showing the same
//! memory. Which of these marks the pages of the looks that find nothing is
//! what decides what can be left unlooked: a write said beforehand comes
//! with its bytes, so one that missed the texture's bytes can be passed
//! over with certainty; a title store cannot.
//!
//! What is kept: per texture tracker (by its address) and page, the reasons
//! it was marked since its look last took it, whether another tracker holds
//! the page too, and the span of the page the writes said beforehand
//! covered. The look takes them for its pages ([`take`]) and counts its
//! class ([`look`]), apart for looks that found the texture's bytes the same
//! and looks that found a change. One line beside "metal streaming split".
//! Nothing acts on it.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::memory_kinds::Why;

/// Whether the switch is on (read once, said once).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if TEST_ON.with(Cell::get) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_DIRTY_WHY");
        if on {
            tracing::info!(
                "VICTORY_METAL_DIRTY_WHY=1: the written pages of each texture look are counted by what marked them, \
                 for looks that found the texture's bytes the same and for those that found a change (\"metal dirty why\" lines)"
            );
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    static TEST_ON: Cell<bool> = const { Cell::new(false) };
}

/// Reasons, as bits of [`PageWhy::bits`].
const FAULT: u8 = 1;
const WRITE: u8 = 2;
const REMAP: u8 = 4;
const MAPPING: u8 = 8;
const SHADERS: u8 = 16;
const OTHER: u8 = 32;
/// Marked because another address showing the same memory was written.
const VIA_ALIAS: u8 = 64;
/// Another tracker held the page when it was marked.
const SHARED: u8 = 128;

/// What marked one page of one tracker since its last take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageWhy {
    bits: u8,
    /// Of the writes said beforehand ([`WRITE`]): the span of the page they
    /// covered, as offsets in it; `lo > hi` for none.
    lo: u32,
    hi: u32,
}

impl PageWhy {
    const NONE: Self = Self { bits: 0, lo: u32::MAX, hi: 0 };
}

thread_local! {
    /// The bytes of the write this thread marks now (`[start, end)`), if known.
    static RANGE: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    /// Whether the marks this thread makes now are of another address showing the memory.
    static ALIASED: Cell<bool> = const { Cell::new(false) };
}

/// While the result lives, the marks this thread makes are of bytes `[start, end)`.
pub(crate) struct Range(Option<(usize, usize)>);

pub(crate) fn range(start: usize, end: usize) -> Range {
    Range(RANGE.with(|r| r.replace(Some((start, end)))))
}

impl Drop for Range {
    fn drop(&mut self) {
        RANGE.with(|r| r.set(self.0));
    }
}

/// While the result lives, the marks this thread makes are of other addresses showing the memory written.
pub(crate) struct Aliased(bool);

pub(crate) fn aliased() -> Aliased {
    Aliased(ALIASED.with(|a| a.replace(true)))
}

impl Drop for Aliased {
    fn drop(&mut self) {
        ALIASED.with(|a| a.set(self.0));
    }
}

/// By tracker (its address) and page.
static PAGES: Mutex<Option<HashMap<usize, BTreeMap<usize, PageWhy>>>> = Mutex::new(None);

fn pages() -> std::sync::MutexGuard<'static, Option<HashMap<usize, BTreeMap<usize, PageWhy>>>> {
    PAGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The bits of `why`.
fn bit(why: Why) -> u8 {
    match why {
        Why::Fault => FAULT,
        Why::Write => WRITE,
        Why::Remap => REMAP,
        Why::Alias => MAPPING,
        Why::Gpu => SHADERS,
        Why::Other => OTHER,
    }
}

/// What a mark of `page` as `why` adds to what the page holds: the reason,
/// another address's or another tracker's, and the span a write said
/// beforehand (`range`, bytes) covers of the page.
fn merged(mut w: PageWhy, page: usize, why: Why, range: Option<(usize, usize)>, aliased: bool, shared: bool) -> PageWhy {
    let page_size = crate::watch::PAGE;
    w.bits |= bit(why) | if aliased { VIA_ALIAS } else { 0 } | if shared { SHARED } else { 0 };
    if why == Why::Write {
        let (a, b) = (page * page_size, (page + 1) * page_size);
        // Without its bytes, or at another address: the whole page.
        let (lo, hi) = match range {
            Some((s, e)) if !aliased && s < b && a < e => (s.max(a) - a, e.min(b) - a),
            _ => (0, page_size),
        };
        w.lo = w.lo.min(lo as u32);
        w.hi = w.hi.max(hi as u32);
    }
    w
}

/// The texture tracker at `tracker` (an address) had `page` marked; `shared`
/// if another tracker holds the page too. Called under the guard lock
/// (`crate::watch`), with the reason the thread marks for now
/// (`crate::memory_kinds::marking`).
pub(crate) fn marked(tracker: usize, page: usize, shared: bool) {
    let why = crate::memory_kinds::current();
    let range = RANGE.with(Cell::get);
    let aliased = ALIASED.with(Cell::get);
    let mut g = pages();
    let w = g.get_or_insert_with(HashMap::new).entry(tracker).or_default().entry(page).or_insert(PageWhy::NONE);
    *w = merged(*w, page, why, range, aliased, shared);
}

/// What marked a page, as `crate::delivery_log` counts it.
pub(crate) fn marked_as(w: Option<PageWhy>) -> crate::delivery_log::Marked {
    use crate::delivery_log::Marked;
    match w {
        None => Marked::Unknown,
        Some(w) if w.bits & (FAULT | WRITE | REMAP | MAPPING | SHADERS | OTHER) == 0 => Marked::Unknown,
        Some(w) if w.bits & FAULT != 0 => Marked::Title,
        Some(w) if w.bits & (REMAP | MAPPING | SHADERS | OTHER) == 0 => Marked::Said,
        Some(_) => Marked::Other,
    }
}

/// The tracker at `tracker` is gone: what it held goes.
pub(crate) fn forget(tracker: usize) {
    if let Some(m) = pages().as_mut() {
        m.remove(&tracker);
    }
}

/// What marked the pages of byte runs `runs` of the tracker at `tracker`,
/// taken out (`None` for a page with no record).
pub(crate) fn take(tracker: usize, runs: &[(usize, usize)]) -> Vec<(usize, Option<PageWhy>)> {
    let page_size = crate::watch::PAGE;
    let mut g = pages();
    let mut held = g.as_mut().and_then(|m| m.get_mut(&tracker));
    let mut out = Vec::new();
    for &(f, e) in runs {
        for page in f / page_size..e.div_ceil(page_size) {
            if out.iter().any(|&(p, _)| p == page) {
                continue;
            }
            let w = held.as_mut().and_then(|h| h.remove(&page));
            out.push((page, w));
        }
    }
    out
}

/// A look's class, by what marked its pages; the most telling first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// A page with no record (marked before the look before took it, or
    /// taken by a look that gave its pages back).
    Unknown,
    /// The title's own store, on a page another tracker holds too.
    TitleShared,
    /// The title's own store, on a page of this texture's alone.
    TitleOwn,
    Remap,
    NewMapping,
    Shaders,
    /// Only writes at other addresses showing the same memory.
    ViaAlias,
    /// Only writes said beforehand, some over the texture's bytes.
    WriteOver,
    /// Only writes said beforehand, none over the texture's bytes: what a
    /// look could pass over with certainty.
    WriteBeside,
}

const CLASSES: usize = Class::WriteBeside as usize + 1;

/// The class of a look at the texture of bytes `[start, end)` whose pages
/// were marked as `pages` says.
pub(crate) fn class(pages: &[(usize, Option<PageWhy>)], start: usize, end: usize) -> Class {
    let page_size = crate::watch::PAGE;
    if pages.is_empty() || pages.iter().any(|(_, w)| w.is_none_or(|w| w.bits == 0)) {
        return Class::Unknown;
    }
    let all = pages.iter().fold(0u8, |b, (_, w)| b | w.map_or(0, |w| w.bits));
    if all & FAULT != 0 {
        let shared = pages.iter().any(|(_, w)| w.is_some_and(|w| w.bits & (FAULT | SHARED) == FAULT | SHARED));
        return if shared { Class::TitleShared } else { Class::TitleOwn };
    }
    if all & REMAP != 0 {
        return Class::Remap;
    }
    if all & MAPPING != 0 {
        return Class::NewMapping;
    }
    if all & SHADERS != 0 {
        return Class::Shaders;
    }
    if all & OTHER != 0 {
        return Class::Unknown;
    }
    if pages.iter().all(|(_, w)| w.is_some_and(|w| w.bits & VIA_ALIAS != 0)) {
        return Class::ViaAlias;
    }
    let over = pages.iter().any(|&(page, w)| {
        w.is_some_and(|w| {
            let (a, b) = (page * page_size + w.lo as usize, page * page_size + w.hi as usize);
            w.lo < w.hi && a < end && start < b
        })
    });
    if over { Class::WriteOver } else { Class::WriteBeside }
}

/// Looks by class: those that found the texture's bytes the same, then those that found a change.
static LOOKS: [[AtomicU64; CLASSES]; 2] = [const { [const { AtomicU64::new(0) }; CLASSES] }; 2];

/// A look at the texture of bytes `[start, end)` took `pages` and found its
/// bytes `same` (no page of it changed) or changed.
pub(crate) fn look(pages: &[(usize, Option<PageWhy>)], start: usize, end: usize, same: bool) {
    let c = class(pages, start, end);
    LOOKS[usize::from(!same)][c as usize].fetch_add(1, Ordering::Relaxed);
}

const NAMES: [&str; CLASSES] = [
    "unknown",
    "title store on a shared page",
    "title store on its own page",
    "remap",
    "new mapping",
    "shaders",
    "only at another address",
    "only writes said before, over it",
    "only writes said before, beside it",
];

fn line(t: &[[u64; CLASSES]; 2], frames: f64) -> String {
    let frames = frames.max(1.0);
    let part = |row: &[u64; CLASSES]| {
        let total: u64 = row.iter().sum();
        let names: Vec<String> = NAMES.iter().zip(row).map(|(name, &n)| format!("{name} {:.1}", n as f64 / frames)).collect();
        format!("{:.1} ({})", total as f64 / frames, names.join(", "))
    };
    format!("looks that found the bytes the same {}; looks that found a change {}", part(&t[0]), part(&t[1]))
}

/// Logs the line for the `frames` frames since the last call; nothing without the switch.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let t: [[u64; CLASSES]; 2] = std::array::from_fn(|i| std::array::from_fn(|c| LOOKS[i][c].swap(0, Ordering::Relaxed)));
    let held: usize = pages().as_ref().map_or(0, |m| m.values().map(BTreeMap::len).sum());
    tracing::info!("metal dirty why (per frame): {}; pages held {held}", line(&t, frames));
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: usize = crate::watch::PAGE;

    fn why(bits: u8, lo: u32, hi: u32) -> Option<PageWhy> {
        Some(PageWhy { bits, lo, hi })
    }

    #[test]
    fn a_write_said_before_keeps_the_span_it_covered_of_each_page() {
        // Bytes 0x1_8000..0x2_4000: the second half of page 1, the first 16 KiB of page 2.
        let r = Some((P + P / 2, 2 * P + P / 4));
        let w = merged(PageWhy::NONE, 1, Why::Write, r, false, false);
        assert_eq!((w.bits, w.lo, w.hi), (WRITE, (P / 2) as u32, P as u32));
        let w = merged(PageWhy::NONE, 2, Why::Write, r, false, false);
        assert_eq!((w.lo, w.hi), (0, (P / 4) as u32));
        // A second write widens it; at another address or without bytes: the whole page.
        let w2 = merged(w, 2, Why::Write, Some((2 * P + P / 2, 2 * P + P / 2 + 16)), false, true);
        assert_eq!((w2.bits, w2.lo, w2.hi), (WRITE | SHARED, 0, (P / 2 + 16) as u32));
        let w3 = merged(PageWhy::NONE, 2, Why::Write, r, true, false);
        assert_eq!((w3.bits, w3.lo, w3.hi), (WRITE | VIA_ALIAS, 0, P as u32));
        let w4 = merged(PageWhy::NONE, 2, Why::Write, None, false, false);
        assert_eq!((w4.lo, w4.hi), (0, P as u32));
        // A fault keeps no span.
        let f = merged(PageWhy::NONE, 2, Why::Fault, None, false, false);
        assert_eq!((f.bits, f.lo > f.hi), (FAULT, true));
    }

    #[test]
    fn a_page_is_counted_by_what_marked_it() {
        use crate::delivery_log::Marked;
        let m = |w| marked_as(w) as usize;
        assert_eq!(m(None), Marked::Unknown as usize);
        assert_eq!(m(why(0, 0, 0)), Marked::Unknown as usize);
        assert_eq!(m(why(WRITE | SHARED | VIA_ALIAS, 0, 16)), Marked::Said as usize);
        assert_eq!(m(why(WRITE | FAULT, 0, 16)), Marked::Title as usize);
        assert_eq!(m(why(WRITE | REMAP, 0, 16)), Marked::Other as usize);
        assert_eq!(m(why(SHADERS, 1, 0)), Marked::Other as usize);
    }

    #[test]
    fn a_look_is_classed_by_the_most_telling_mark_of_its_pages() {
        // The texture: bytes 0x1_0000..0x1_4000 of page 1.
        let (s, e) = (P, P + P / 4);
        let beside = why(WRITE, (P / 2) as u32, P as u32);
        let over = why(WRITE, 0, 16);
        assert_eq!(class(&[(1, beside)], s, e), Class::WriteBeside);
        assert_eq!(class(&[(1, over)], s, e), Class::WriteOver);
        assert_eq!(class(&[(1, beside), (1, over)], s, e), Class::WriteOver);
        assert_eq!(class(&[(1, why(FAULT | SHARED, u32::MAX, 0))], s, e), Class::TitleShared);
        assert_eq!(class(&[(1, why(FAULT, u32::MAX, 0)), (2, why(WRITE | SHARED, 0, 8))], s, e), Class::TitleOwn);
        assert_eq!(class(&[(1, beside), (2, why(REMAP, u32::MAX, 0))], s, e), Class::Remap);
        assert_eq!(class(&[(1, why(MAPPING, u32::MAX, 0))], s, e), Class::NewMapping);
        assert_eq!(class(&[(1, why(SHADERS | VIA_ALIAS, u32::MAX, 0))], s, e), Class::Shaders);
        assert_eq!(class(&[(1, why(WRITE | VIA_ALIAS, 0, P as u32))], s, e), Class::ViaAlias);
        // A page with no record, or none at all: unknown.
        assert_eq!(class(&[(1, beside), (2, None)], s, e), Class::Unknown);
        assert_eq!(class(&[], s, e), Class::Unknown);
        assert_eq!(class(&[(1, why(OTHER, u32::MAX, 0))], s, e), Class::Unknown);
    }

    #[test]
    fn marks_are_kept_per_tracker_until_a_look_takes_them() {
        TEST_ON.with(|t| t.set(true));
        let (a, b) = (0x7000_0001usize, 0x7000_0002usize);
        {
            let _w = crate::memory_kinds::marking(Why::Write);
            let _r = range(10 * P + 100, 10 * P + 200);
            marked(a, 10, false);
            marked(b, 10, true);
        }
        {
            let _w = crate::memory_kinds::marking(Why::Fault);
            marked(a, 11, false);
        }
        let got = take(a, &[(10 * P, 12 * P), (11 * P, 11 * P + 1)]);
        assert_eq!(got.len(), 2, "each page once: {got:?}");
        assert_eq!(got[0], (10, why(WRITE, 100, 200)));
        assert_eq!(got[1].1.map(|w| w.bits), Some(FAULT));
        // Taken out: a second look finds no record.
        assert_eq!(take(a, &[(10 * P, 11 * P)]), vec![(10, None)]);
        // The other tracker's are its own, and go with it.
        assert_eq!(take(b, &[(10 * P, 11 * P)])[0].1.map(|w| w.bits), Some(WRITE | SHARED));
        marked(b, 12, false);
        forget(b);
        assert_eq!(take(b, &[(12 * P, 13 * P)]), vec![(12, None)]);
        TEST_ON.with(|t| t.set(false));
    }

    #[test]
    fn the_line_gives_each_class_per_frame() {
        let mut t = [[0u64; CLASSES]; 2];
        t[0][Class::WriteBeside as usize] = 30;
        t[0][Class::TitleShared as usize] = 10;
        t[1][Class::WriteOver as usize] = 4;
        let text = line(&t, 2.0);
        assert!(text.starts_with("looks that found the bytes the same 20.0 (unknown 0.0, title store on a shared page 5.0, "), "{text}");
        assert!(text.contains("only writes said before, beside it 15.0); looks that found a change 2.0 ("), "{text}");
        assert!(text.contains("only writes said before, over it 2.0, "), "{text}");
    }
}
