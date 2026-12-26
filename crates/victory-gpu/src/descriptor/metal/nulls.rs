//! mac: `VICTORY_SLOT_NULLS=1` (off by default): a slot whose record names
//! an empty reference (a view of no resource, or a placed texture view at
//! address 0) is written from what was worked out of that record once.
//!
//! The title fills its tables with such views, some 4,900 a frame, and each
//! went the whole usual way: the view pinned, its texture looked for, its
//! address words and stride made. What comes of it depends on the view's
//! description alone: the null texture or texture buffer of its kind, which
//! is made once and stays for the run, the words and the stride. The answer
//! is made by the functions the usual way calls ([`super::entry`],
//! `host::address_words`, `host::view_stride`, `host::view_kind`) and kept
//! by each thread.
//!
//! What is kept never goes stale. A placed view's shape number is never
//! given to another shape. An entry of the view table is freed only when a
//! resource it names is released; a view that names none is there for the
//! run, and an entry that did name one comes back under a new generation,
//! which is part of what is looked up.
//!
//! The slot is written as every other ([`super::MetalHeap::write_made_in_stripe`]),
//! so what it held before (a texture, a depth texture, a wrap) is let go.
//!
//! `=check`: the slot is worked out so, made the usual way, and the two are
//! compared whole ([`same`]); differences are counted.
//!
//! With `VICTORY_METAL_AB=slot_nulls` it is on in half B alone; which half
//! it is is asked once for a sync of changed slots. The check has no halves.
//!
//! Only with `VICTORY_VIEW_SHAPE_PADDING=2`: a thread keeps a number for
//! each shape, and without that the title's shapes run to millions.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use super::{Entry, MadeSlot, SlotMeta};
use crate::descriptor::{View, inline};
use crate::metal::upload_stats::kind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    On,
    /// On in half B of `VICTORY_METAL_AB=slot_nulls`.
    Halves,
    Check,
}

/// The setting, and what to warn of.
fn rule(value: Option<&str>, few_shapes: bool, halves: bool) -> (Mode, Option<&'static str>) {
    let mode = match value.map(str::trim) {
        Some("1") if halves => Mode::Halves,
        Some("1") => Mode::On,
        Some("check") => Mode::Check,
        _ => return (Mode::Off, None),
    };
    if !few_shapes {
        return (Mode::Off, Some("VICTORY_SLOT_NULLS does nothing without VICTORY_VIEW_SHAPE_PADDING=2"));
    }
    (mode, None)
}

/// Tests set the mode for the process (0: the environment's; 1 on, 2 check).
pub(super) static TEST_MODE: AtomicU8 = AtomicU8::new(0);

pub(super) fn mode() -> Mode {
    if cfg!(test) {
        match TEST_MODE.load(Ordering::Relaxed) {
            1 => return Mode::On,
            2 => return Mode::Check,
            _ => {}
        }
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("VICTORY_SLOT_NULLS").ok();
        let (mode, nothing) = rule(value.as_deref(), inline::shapes_are_few(), crate::ab_frames::names("slot_nulls"));
        if let Some(why) = nothing {
            tracing::warn!("{why}");
        }
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "VICTORY_SLOT_NULLS: slots of empty references are written from what their records gave once \
                 (the \"empty references\" line after the frame summary)"
            );
        }
        mode
    })
}

/// What a sync of changed slots does of them: asked once, at its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Now {
    Off,
    On,
    Check,
}

pub(super) fn now() -> Now {
    match mode() {
        Mode::Off => Now::Off,
        Mode::On => Now::On,
        Mode::Check => Now::Check,
        Mode::Halves if crate::frame::half_b(crate::frame::current()) => Now::On,
        Mode::Halves => Now::Off,
    }
}

/// What an empty reference's description gives a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Null {
    entry: Entry,
    words: [u32; 4],
    stride: u32,
}

/// `view` made by the usual functions; `Some(None)`: it is not to be kept
/// (it is no empty reference, or making it noted more than its entry);
/// `None`: no null texture to name yet, to be asked again.
fn work_out(view: &View) -> Option<Option<Null>> {
    let empty = match view {
        View::Shader(0, _) | View::Unordered(0, 0, _) => true,
        View::Placed(_, resource, desc) => resource[0] != 1 && desc[10] == 0 && desc[11] == 0,
        _ => false,
    };
    if !empty {
        return Some(None);
    }
    let mut meta = SlotMeta::default();
    let entry = super::entry(view, false, &mut meta);
    if entry.view == 0 {
        return None;
    }
    let bare = meta.kind == kind::EMPTY
        && (meta.wrap_id, meta.wrap_handle, meta.null_view, meta.missed_va, meta.tex_root) == (0, 0, 0, 0, 0)
        && meta.texture.is_none()
        && meta.depth.is_none()
        && meta.texback.is_none()
        && meta.named.is_none()
        && meta.unkept == 0
        && !meta.mip;
    Some(bare.then(|| Null {
        entry,
        words: crate::descriptor::host::address_words(Some(view), crate::shader_cache::descriptor_as_data()),
        stride: crate::descriptor::host::view_stride(view) | crate::descriptor::host::view_kind(view),
    }))
}

/// Entries of the view table and shapes past this many are left to the
/// usual way (a thread keeps 8 bytes an entry and 4 a shape).
const MOST: usize = 1 << 20;

/// A record looked at before that names no empty reference; one that does
/// is its place in [`Known::nulls`] plus 2; 0: not looked at.
const NONE: u32 = 1;

/// What the thread knows of the records it met.
struct Known {
    /// By entry of the view table: the generation looked at (0: none), and what it is.
    entries: Vec<(u32, u32)>,
    /// By shape number, for the shape at address 0.
    shapes: Vec<u32>,
    nulls: Vec<Null>,
}

impl Known {
    const NEW: Known = Known { entries: Vec::new(), shapes: Vec::new(), nulls: Vec::new() };

    fn number(&mut self, null: Option<Null>) -> u32 {
        let Some(null) = null else { return NONE };
        let at = self.nulls.iter().position(|n| *n == null).unwrap_or_else(|| {
            self.nulls.push(null);
            self.nulls.len() - 1
        });
        at as u32 + 2
    }

    fn at(&self, number: u32) -> Option<Null> {
        number.checked_sub(2).map(|at| self.nulls[at as usize])
    }

    /// What entry `i` of the view table under `generation` gives.
    fn entry(&mut self, i: u32, generation: u32) -> Option<Null> {
        let place = i as usize;
        if let Some(&(known, number)) = self.entries.get(place)
            && known == generation
        {
            return self.at(number);
        }
        if place >= MOST {
            return None;
        }
        // (A stale record is asked again: the usual way makes it an unwritten slot.)
        let made = match crate::descriptor::empty_entry(i, generation)? {
            Some(view) => work_out(&view)?,
            None => None,
        };
        if self.entries.len() <= place {
            self.entries.resize(place + 1, (0, 0));
        }
        self.entries[place] = (generation, self.number(made));
        made
    }

    /// What shape `number` gives at address 0.
    fn shape(&mut self, number: usize) -> Option<Null> {
        if let Some(&known) = self.shapes.get(number)
            && known != 0
        {
            return self.at(known);
        }
        if number >= MOST {
            return None;
        }
        let made = work_out(&inline::placed_view(number, 0)?)?;
        if self.shapes.len() <= number {
            self.shapes.resize(number + 1, 0);
        }
        self.shapes[number] = self.number(made);
        made
    }
}

thread_local! {
    static KNOWN: RefCell<Known> = const { RefCell::new(Known::NEW) };
}

/// Which records: of the view table, or placed at address 0.
pub(super) const TABLE: usize = 0;
pub(super) const PLACED: usize = 1;

/// The slot of record words `i`, `generation`, if they name an empty
/// reference, for a heap with or without its address and stride tables.
pub(super) fn slot(i: u32, generation: u32, addresses: bool, strides: bool) -> Option<(MadeSlot, usize)> {
    let (null, from) = match inline::kind(generation) {
        0 => (KNOWN.with_borrow_mut(|k| k.entry(i, generation))?, TABLE),
        inline::PLACED => {
            let (0, number) = inline::placed(i, generation)? else { return None };
            (KNOWN.with_borrow_mut(|k| k.shape(number))?, PLACED)
        }
        _ => return None,
    };
    let made = MadeSlot {
        entry: null.entry,
        meta: SlotMeta::default(),
        words: if addresses { null.words } else { [0; 4] },
        stride: if strides { null.stride } else { 0 },
        has_view: true,
        epoch_before: 0,
    };
    Some((made, from))
}

/// Whether two slots are the same in all that is written and kept of a
/// slot (not when they were made).
fn same(a: &MadeSlot, b: &MadeSlot) -> bool {
    let meta = |m: &SlotMeta| {
        (
            (m.wrap_id, m.wrap_handle, m.null_view, m.missed_va),
            (m.texture.is_some(), m.depth.is_some(), m.texback, m.tex_root),
            (m.kind, m.named, m.unkept),
            (m.mip, m.mip_ident, m.mip_null),
        )
    };
    (a.entry, a.words, a.stride, a.has_view) == (b.entry, b.words, b.stride, b.has_view) && meta(&a.meta) == meta(&b.meta)
}

/// Since the last [`take`]: slots written so, by [`TABLE`] and [`PLACED`];
/// with the check, slots compared and those that differed, those that
/// differed since the start, and those worked out and not made since.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

thread_local! {
    /// This thread's, not poured out yet ([`all_made`]): not every slot
    /// writes the counters all threads share.
    static LOCAL: Cell<[u64; 2]> = const { Cell::new([0; 2]) };
    /// The check: what was worked out for the slots this thread is about to make the usual way.
    static EXPECTED: RefCell<Vec<(u64, MadeSlot)>> = const { RefCell::new(Vec::new()) };
}

/// A slot was written so.
pub(super) fn made(from: usize) {
    LOCAL.with(|c| {
        let mut counts = c.get();
        counts[from] += 1;
        c.set(counts);
    });
}

/// The check: the slot of record `key` is made the usual way next, on this thread.
pub(super) fn expect(key: u64, slot: MadeSlot) {
    EXPECTED.with_borrow_mut(|e| e.push((key, slot)));
}

/// The check: the slot of record `key` was just made the usual way as `usual`.
pub(super) fn check(key: u64, usual: &MadeSlot) {
    let Some((_, short)) = EXPECTED.with_borrow_mut(|e| e.iter().position(|x| x.0 == key).map(|i| e.swap_remove(i))) else { return };
    CHECKED[0].fetch_add(1, Ordering::Relaxed);
    if !same(&short, usual) {
        CHECKED[1].fetch_add(1, Ordering::Relaxed);
        if CHECKED[2].fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                key = format_args!("{key:#x}"),
                kept = ?(short.entry, short.words, short.stride),
                usual = ?(usual.entry, usual.words, usual.stride, usual.meta.kind, usual.meta.wrap_id, usual.meta.missed_va),
                "VICTORY_SLOT_NULLS=check: an empty reference made the usual way is not what was kept of its record"
            );
        }
    }
}

/// The slots of a hold of the stripe's lock are all made: the thread's
/// counts go into the shared ones, and one the check expected of the usual
/// way and that it did not come to make was not compared, and is counted.
pub(super) fn all_made(now: Now) {
    match now {
        Now::Off => {}
        Now::On => {
            for (shared, n) in MADE.iter().zip(LOCAL.with(|c| c.replace([0; 2]))) {
                if n != 0 {
                    shared.fetch_add(n, Ordering::Relaxed);
                }
            }
        }
        Now::Check => {
            let unmet = EXPECTED.with_borrow_mut(|e| std::mem::take(e).len());
            if unmet != 0 {
                CHECKED[3].fetch_add(unmet as u64, Ordering::Relaxed);
            }
        }
    }
}

/// The counts since the last call: written so (table, placed); compared,
/// differed, and differed and not made since the start.
pub(super) fn take() -> ([u64; 2], [u64; 4]) {
    let since = |i: usize| CHECKED[i].swap(0, Ordering::Relaxed);
    let so_far = |i: usize| CHECKED[i].load(Ordering::Relaxed);
    (std::array::from_fn(|i| MADE[i].swap(0, Ordering::Relaxed)), [since(0), since(1), so_far(2), so_far(3)])
}

fn text(mode: Mode, frames: f64, in_b: u64, (made, checked): ([u64; 2], [u64; 4])) -> String {
    let written = |frames: f64| {
        format!(
            "{:.0} a frame of the view table and {:.0} placed at address 0 written from what their records gave once",
            made[TABLE] as f64 / frames,
            made[PLACED] as f64 / frames
        )
    };
    match mode {
        Mode::Check => format!(
            "empty references (VICTORY_SLOT_NULLS=check): {:.0} a frame worked out from their records, made the usual way and compared, \
             {} of them not the same ({} since the start), {} so far not made by the usual way (not compared)",
            checked[0] as f64 / frames,
            checked[1],
            checked[2],
            checked[3]
        ),
        Mode::Halves => format!(
            "empty references (VICTORY_SLOT_NULLS=1, VICTORY_METAL_AB=slot_nulls): in the {in_b} frames of half B {}",
            written(in_b.max(1) as f64)
        ),
        _ => format!("empty references (VICTORY_SLOT_NULLS=1): {}", written(frames)),
    }
}

/// The line for every frame summary, over its `frames` frames; `None`
/// without the switch.
pub(crate) fn line(frames: f64) -> Option<String> {
    let mode = mode();
    if mode == Mode::Off {
        return None;
    }
    static FROM: AtomicU64 = AtomicU64::new(0);
    let now = crate::frame::current();
    let in_b = (FROM.swap(now, Ordering::Relaxed)..now).rev().take(4096).filter(|&f| crate::frame::half_b(f)).count() as u64;
    Some(text(mode, frames.max(1.0), in_b, take()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_its_halves_and_its_check() {
        for (value, few, once, want) in [
            (None, true, true, Mode::Off),
            (Some("0"), true, false, Mode::Off),
            (Some(" 1 "), true, false, Mode::On),
            (Some("1"), true, true, Mode::Halves),
            (Some("check"), true, true, Mode::Check),
        ] {
            assert_eq!(rule(value, few, once), (want, None), "{value:?} {few} {once}");
        }
        let (mode, why) = rule(Some("1"), false, true);
        assert!(mode == Mode::Off && why.is_some());
    }

    /// Slots of empty references of every sort are, with the switch, what
    /// the usual way makes of them, in their entries, tables and
    /// book-keeping, the first time and from what was kept; the check finds
    /// none that differs, and tells one that does.
    #[test]
    fn an_empty_reference_is_written_as_the_usual_way_makes_it() {
        use super::super::{MetalHeap, made as kept};
        use crate::mac_switches::ViewInline;
        let name = "an_empty_reference_is_written_as_the_usual_way_makes_it";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        // (The switch is the process's while this runs.)
        let _alone = kept::RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        if mode() != Mode::Off {
            println!("SKIPPED {name}: VICTORY_SLOT_NULLS is on for the process");
            return;
        }
        /// The switch off again for the process, whatever the test's end.
        struct Off;
        impl Drop for Off {
            fn drop(&mut self) {
                TEST_MODE.store(0, Ordering::Relaxed);
            }
        }
        let _off = Off;
        // Shader views: format, dimension, the identity mapping, one level (a buffer: 32 records of 16 bytes).
        let shader = |format: u32, dimension: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1], d[2]) = (format, dimension, 0x1688);
            if dimension == 1 { (d[6], d[7]) = (32, 16) } else { d[5] = 1 }
            d
        };
        let unordered = |format: u32, dimension: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1]) = (format, dimension);
            d
        };
        // A 2D texture of 64 by 32 texels with 3 levels, placed nowhere.
        let placed = |is_unordered: bool, d: [u32; 10]| {
            let mut resource = [0u32; 14];
            (resource[0], resource[4], resource[6], resource[7], resource[8], resource[9]) = (3, 64, 32, 3 << 16 | 1, 28, 1);
            let mut desc = [0u32; 16];
            desc[..10].copy_from_slice(&d);
            View::Placed(is_unordered, resource, desc)
        };
        let views = [
            View::Shader(0, Some(shader(28, 4))),
            View::Shader(0, Some(shader(42, 4))),
            View::Shader(0, Some(shader(28, 2))),
            View::Shader(0, Some(shader(0, 1))),
            View::Shader(0, None),
            View::Unordered(0, 0, Some(unordered(43, 8))),
            View::Unordered(0, 0, Some(unordered(42, 1))),
            placed(false, shader(28, 4)),
            placed(true, unordered(28, 4)),
        ];
        let count = views.len();
        let mut records = vec![[0u32; 4]; count];
        for (at, view) in records.iter_mut().zip(&views) {
            crate::descriptor::record_as(std::ptr::from_mut(at) as u64, view.clone(), ViewInline::All);
        }
        assert_eq!(records.iter().filter(|r| inline::kind(r[2]) == 0).count(), 7, "{name}: entries of the view table");
        let start = records.as_ptr() as u64;
        // What is written and kept of each slot of a new heap in this mode.
        let made_in = |mode: u8| {
            TEST_MODE.store(mode, Ordering::Relaxed);
            let heap = MetalHeap::new(false, 16).expect("a view heap");
            heap.sync_ranges(&[(0, count as u32)], start, 16);
            TEST_MODE.store(0, Ordering::Relaxed);
            (0..count)
                .map(|slot| {
                    // SAFETY: inside the heap's entries and tables, a slot of the sixteen.
                    unsafe {
                        (
                            heap.entries.add(slot).read(),
                            heap.memory.as_ref().expect("tables").1.at.cast::<[u32; 4]>().add(slot).read(),
                            heap.strides.as_ref().expect("strides").at.cast::<u32>().add(slot).read(),
                            heap.keys[slot].load(Ordering::Acquire),
                            heap.slot_wraps[slot].load(Ordering::Relaxed),
                            heap.slot_nulls[slot].load(Ordering::Relaxed),
                        )
                    }
                })
                .collect::<Vec<_>>()
        };
        let usual = made_in(0);
        assert!(usual.iter().all(|slot| slot.0.view != 0 && slot.3 != 0), "{name}: {usual:?}");
        let _ = take();
        for round in 0..2 {
            assert_eq!(made_in(1), usual, "{name}: round {round}");
            // (Other tests' heaps make slots meanwhile: at least this heap's.)
            let (written, _) = take();
            assert!(written[TABLE] >= 7 && written[PLACED] >= 2, "{name}: round {round}: {written:?}");
        }
        assert_eq!(made_in(2), usual, "{name}: with the check the slots are the usual way's");
        let (written, checked) = take();
        assert_eq!(written, [0; 2], "{name}: the check writes none itself");
        assert!(checked[0] >= 9 && checked[1..3] == [0, 0], "{name}: {checked:?}");
        // One that differs is told.
        let [_, i, generation, _] = records[0];
        let worked = || slot(i, generation, true, true).expect("an empty reference").0;
        let mut other = worked();
        other.words[1] += 1;
        expect(0x5108, worked());
        check(0x5108, &other);
        expect(0x5109, worked());
        all_made(Now::Check);
        let (_, checked) = take();
        assert!(checked[1] == 1 && checked[3] >= 1, "{name}: {checked:?}");
        // A view of memory, and a stale record, are the usual way's.
        let mut constant = [0u32; 4];
        crate::descriptor::record_as(std::ptr::from_mut(&mut constant) as u64, View::Constant(0x1000, 256), ViewInline::All);
        assert!(slot(constant[1], constant[2], true, true).is_none());
        assert!(slot(i, generation + 1, true, true).is_none());
        assert!(slot(i, generation, true, true).is_some(), "{name}: still kept after a stale record of its entry");
    }

    #[test]
    fn the_line_says_how_many_were_written_so() {
        let counts = ([6000, 3000], [0; 4]);
        assert_eq!(
            text(Mode::Halves, 100.0, 30, counts),
            "empty references (VICTORY_SLOT_NULLS=1, VICTORY_METAL_AB=slot_nulls): in the 30 frames of half B 200 a frame of the view table \
             and 100 placed at address 0 written from what their records gave once"
        );
        assert!(text(Mode::On, 100.0, 30, counts).contains(": 60 a frame of the view table and 30 placed"));
        assert!(text(Mode::Check, 100.0, 0, ([0; 2], [4900, 2, 3, 1])).contains(
            "49 a frame worked out from their records, made the usual way and compared, 2 of them not the same (3 since the start), 1 so far"
        ));
    }
}
