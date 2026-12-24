//! mac: what a burst of released views costs beside slots being made
//! (`crate::metal::memory::unwrap_deferred_all`): one release at a time, as
//! the title's mapping calls did, against all in one call. A bench: it
//! prints, and asserts only that both ways leave the same state.
//!
//! The shape is that of slow frames 4830 and 5220 of the run of 21 Dec 2026
//! (64 and 185 releases): threads that make slots without pause, threads
//! that only compute, more of them than cores, and one thread that releases
//! views, at the priority the title gives its memory threads or at normal.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};

use super::*;
use crate::metal::memory::{VIEW_NOLOCK_TEST, translate, unwrap_deferred, unwrap_deferred_all, wrap_slice};

const VIEW_BYTES: usize = 1 << 16;
/// Pages behind all views, views that come and go in bursts, views that stay.
const PAGES: usize = 64;
const BURST: usize = 64;
const STAY: usize = 24_000;
const N_SLOTS: u32 = 1 << 16;
const MAKERS: usize = 5;
const BURSTS: usize = 40;

/// Which of the mapping path's switches a run has on.
#[derive(Clone, Copy, Default)]
struct Way {
    /// Releases in one call (`VICTORY_RELEASE_TOGETHER=1`).
    together: bool,
    /// Views enter without `BUILDING` alone (`VICTORY_MIRROR_VIEW_NOLOCK=1`).
    nolock: bool,
    /// Syncs let `BUILDING` go between pieces (`VICTORY_BUILDING_SHORT=1`).
    short: bool,
}

/// The bursts' times and what the makers got done beside them.
struct Took {
    /// A burst of views let go of, and one of views entered.
    ms: Vec<f64>,
    enter_ms: Vec<f64>,
    longest_sync_ms: f64,
    syncs: u64,
    secs: f64,
}

fn run(views: u64, handle: u64, gpu: u64, heap: &MetalHeap, tables: [u64; 2], priority: i32, way: Way) -> Took {
    let Way { together, nolock, short } = way;
    VIEW_NOLOCK_TEST.store(nolock, Ordering::Relaxed);
    BUILDING_SHORT_TEST.store(short, Ordering::Relaxed);
    let (stop, longest, syncs) = (AtomicBool::new(false), AtomicU64::new(0), AtomicU64::new(0));
    let (mut ms, mut enter_ms) = (Vec::with_capacity(BURSTS), Vec::with_capacity(BURSTS));
    let began = Instant::now();
    std::thread::scope(|s| {
        for k in 0..4 {
            let stop = &stop;
            s.spawn(move || {
                // Two as our DirectStorage workers under `VICTORY_THREAD_PRIORITY=ds`, two at normal.
                // SAFETY: a plain call on our own thread.
                unsafe { SetThreadPriority(GetCurrentThread(), i32::from(k < 2)) };
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..20_000 {
                        std::hint::spin_loop();
                    }
                }
            });
        }
        for maker in 0..MAKERS as u32 {
            let (stop, longest, syncs) = (&stop, &longest, &syncs);
            s.spawn(move || {
                let per = N_SLOTS / MAKERS as u32;
                let mut turn = 0;
                while !stop.load(Ordering::Relaxed) {
                    turn += 1;
                    let one = Instant::now();
                    heap.sync_ranges(&[(maker * per, (maker + 1) * per)], tables[turn % 2], 16);
                    longest.fetch_max(one.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    syncs.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        let (stop, ms, enter_ms) = (&stop, &mut ms, &mut enter_ms);
        s.spawn(move || {
            // SAFETY: a plain call on our own thread.
            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
            let at = |k: usize| views as usize + k * VIEW_BYTES;
            for burst in 0..BURSTS {
                let one = Instant::now();
                for k in 0..BURST {
                    let offset = ((burst + k) % PAGES) * VIEW_BYTES;
                    wrap_slice(at(k), VIEW_BYTES, handle, offset, gpu + offset as u64);
                }
                enter_ms.push(one.elapsed().as_secs_f64() * 1e3);
                assert!((0..BURST).all(|k| translate(at(k) as u64, 256).is_some()), "an entered view is not found");
                std::thread::sleep(Duration::from_millis(15));
                let one = Instant::now();
                if together {
                    let all: Vec<(usize, usize)> = (0..BURST).map(|k| (at(k), VIEW_BYTES)).collect();
                    unwrap_deferred_all(&all);
                } else {
                    for k in 0..BURST {
                        unwrap_deferred(at(k), VIEW_BYTES);
                    }
                }
                ms.push(one.elapsed().as_secs_f64() * 1e3);
                assert!((0..BURST).all(|k| translate(at(k) as u64, 256).is_none()), "a released view is still found");
            }
            stop.store(true, Ordering::Relaxed);
        });
    });
    VIEW_NOLOCK_TEST.store(false, Ordering::Relaxed);
    BUILDING_SHORT_TEST.store(false, Ordering::Relaxed);
    ms.sort_by(f64::total_cmp);
    enter_ms.sort_by(f64::total_cmp);
    Took { ms, enter_ms, longest_sync_ms: longest.load(Ordering::Relaxed) as f64 / 1e6, syncs: syncs.load(Ordering::Relaxed), secs: began.elapsed().as_secs_f64() }
}

/// Views released together leave what the same views released one by one
/// leave: they are found no more, nor any span over one of them however far
/// below it the span starts; slots made from them are null and marked; their
/// neighbours stay.
#[test]
fn views_released_together_are_gone_as_one_by_one() {
    let name = "views_released_together_are_gone_as_one_by_one";
    let Some(m) = crate::metal::metal() else {
        println!("SKIPPED {name}: no Metal bridge");
        return;
    };
    let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // More views than one hold takes, and some that stay behind them.
    const GO: usize = 80;
    const N: usize = GO + 16;
    // SAFETY: fresh allocations of ours; the views' addresses are reserved only.
    let alloc = |bytes: usize, kind| unsafe { VirtualAlloc(std::ptr::null(), bytes, kind, PAGE_READWRITE) } as u64;
    let commit = MEM_RESERVE | MEM_COMMIT;
    let (backing, table) = (alloc(PAGES * VIEW_BYTES, commit), alloc(N * 16, commit));
    let section = m.wrap(backing as *const u8, PAGES * VIEW_BYTES).expect("a buffer over the pages");
    let (handle, gpu) = (section.handle, section.gpu);
    let mut left = Vec::new();
    for together in [false, true] {
        let views = alloc(N * VIEW_BYTES, MEM_RESERVE) as usize;
        let at = |k: usize| views + k * VIEW_BYTES;
        for k in 0..N {
            let offset = (k % PAGES) * VIEW_BYTES;
            wrap_slice(at(k), VIEW_BYTES, handle, offset, gpu + offset as u64);
            let [i, generation] = super::super::inline::words(&View::Constant(at(k) as u64, 256), false).expect("named whole");
            // SAFETY: inside the table, 16 bytes a record.
            unsafe { ((table + k as u64 * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        }
        // One span over views that stay and the last that goes (it starts far below that one),
        // one over two that stay.
        let far = at(1) as u64 + 0x8000;
        // All of the range in one place: over several views, a span.
        let whole = |va: u64, len: usize| translate(va, len as u64).is_some_and(|p| p.left >= len);
        assert!(whole(far, 6 * VIEW_BYTES) && whole(at(GO + 4) as u64 + 0x8000, VIEW_BYTES));
        let heap = MetalHeap::new(false, N as u32).expect("a view heap");
        heap.sync_ranges(&[(0, N as u32)], table, 16);
        // Every other view of the first `GO`, and view 6, the far span's end.
        let go: Vec<(usize, usize)> = (0..GO).filter(|k| k % 2 == 0).map(|k| (at(k), VIEW_BYTES)).chain([(at(0), VIEW_BYTES)]).collect();
        let tokens = if together {
            unwrap_deferred_all(&go)
        } else {
            go.iter().map(|&(at, len)| unwrap_deferred(at, len)).collect()
        };
        assert_eq!(tokens.len(), go.len());
        assert_eq!(tokens.last(), Some(&None), "a view released already leaves nothing to wait for");
        let found: Vec<bool> = (0..N).map(|k| translate(at(k) as u64, 256).is_some()).collect();
        let marked: Vec<bool> = (0..N).map(|k| heap.keys[k].load(Ordering::Acquire) == FORGOTTEN_KEY).collect();
        for k in 0..N {
            assert_eq!(found[k], k >= GO || k % 2 == 1, "view {k}, together {together}");
            assert_eq!(marked[k], k < GO && k % 2 == 0, "slot {k}, together {together}");
        }
        assert!(!whole(far, 6 * VIEW_BYTES), "a span over a released view is found, together {together}");
        assert!(whole(at(GO + 4) as u64 + 0x8000, VIEW_BYTES));
        left.push((found, marked));
        for k in 0..N {
            let _ = unwrap_deferred(at(k), VIEW_BYTES);
        }
        drop(heap);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(views as *mut _, 0, MEM_RELEASE) };
    }
    assert_eq!(left[0], left[1]);
    m.release(handle);
    for at in [backing, table] {
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}

/// The benches' views, slots and records, and `each` run on them.
fn with_views(name: &str, each: impl Fn(&dyn Fn(i32, Way) -> Took)) {
    let Some(m) = crate::metal::metal() else {
        println!("SKIPPED {name}: no Metal bridge");
        return;
    };
    let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: fresh allocations of ours; the views' addresses are reserved only.
    let alloc = |bytes: usize, kind| unsafe { VirtualAlloc(std::ptr::null(), bytes, kind, PAGE_READWRITE) } as u64;
    let commit = MEM_RESERVE | MEM_COMMIT;
    let (backing, views) = (alloc(PAGES * VIEW_BYTES, commit), alloc((BURST + STAY) * VIEW_BYTES, MEM_RESERVE));
    let tables = [alloc(N_SLOTS as usize * 16, commit), alloc(N_SLOTS as usize * 16, commit)];
    assert!(backing != 0 && views != 0 && tables.iter().all(|&t| t != 0));
    let section = m.wrap(backing as *const u8, PAGES * VIEW_BYTES).expect("a buffer over the pages");
    let (handle, gpu) = (section.handle, section.gpu);
    for k in BURST..BURST + STAY {
        let offset = (k % PAGES) * VIEW_BYTES;
        wrap_slice(views as usize + k * VIEW_BYTES, VIEW_BYTES, handle, offset, gpu + offset as u64);
    }
    // Spans: ranges over two views, of the views that stay.
    for k in (BURST..BURST + STAY - 1).step_by(8) {
        translate(views + (k * VIEW_BYTES) as u64 + 0x8000, VIEW_BYTES as u64);
    }
    for slot in 0..N_SLOTS as usize {
        for (t, table) in tables.iter().enumerate() {
            // One slot in sixteen names a view of the bursts.
            let view = if slot % 16 == 0 { (slot / 16 + t) % BURST } else { BURST + (slot * 7 + t) % STAY };
            let address = views + (view * VIEW_BYTES) as u64 + (slot % 128) as u64 * 256;
            let [i, generation] = super::super::inline::words(&View::Constant(address, 256), false).expect("named whole");
            // SAFETY: inside the table, 16 bytes a record.
            unsafe { ((table + slot as u64 * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        }
    }
    let heap = MetalHeap::new(false, N_SLOTS).expect("a view heap");
    each(&|priority, way| run(views, handle, gpu, &heap, tables, priority, way));
    for k in 0..BURST + STAY {
        let _ = unwrap_deferred(views as usize + k * VIEW_BYTES, VIEW_BYTES);
    }
    drop(heap);
    m.release(handle);
    for at in [backing, views, tables[0], tables[1]] {
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}

#[test]
#[ignore = "a bench of about 90 s that loads every core: run alone"]
fn a_burst_of_releases_beside_slots_being_made() {
    let name = "a_burst_of_releases_beside_slots_being_made";
    with_views(name, |run| {
        for (what, priority) in [("below normal", -1), ("normal", 0)] {
            for together in [false, true, false, true] {
                let t = run(priority, Way { together, ..Way::default() });
                println!(
                    "{name}: releasing thread {what}, {BURST} releases {}: burst ms p50 {:.2} p95 {:.2} worst {:.2}; makers' syncs/s {:.0}, the longest {:.1} ms",
                    if together { "together  " } else { "one by one" },
                    t.ms[BURSTS / 2],
                    t.ms[BURSTS * 95 / 100],
                    t.ms[BURSTS - 1],
                    t.syncs as f64 / t.secs,
                    t.longest_sync_ms
                );
            }
        }
    });
}

/// Views entering and going with each of the mapping path's switches: none,
/// the syncs' shorter holds alone (the installed profile), the two of the
/// candidate, and all three. Each way runs twice, the second time in the
/// opposite order.
#[test]
#[ignore = "a bench of about 90 s that loads every core: run alone"]
fn views_entering_and_going_beside_slots_being_made() {
    let name = "views_entering_and_going_beside_slots_being_made";
    let two = Way { together: true, nolock: true, short: false };
    let ways = [
        ("no switch     ", Way::default()),
        ("as installed  ", Way { short: true, ..Way::default() }),
        ("two switches  ", two),
        ("and short ones", Way { short: true, ..two }),
    ];
    with_views(name, |run| {
        for (what, way) in ways.iter().chain(ways.iter().rev()) {
            let t = run(-1, *way);
            let of = |ms: &[f64]| format!("p50 {:.2} p95 {:.2} worst {:.2}", ms[BURSTS / 2], ms[BURSTS * 95 / 100], ms[BURSTS - 1]);
            println!(
                "{name}: {what}: {BURST} views enter ms {}; go ms {}; makers' syncs/s {:.0}, the longest {:.1} ms",
                of(&t.enter_ms),
                of(&t.ms),
                t.syncs as f64 / t.secs,
                t.longest_sync_ms
            );
        }
    });
}
