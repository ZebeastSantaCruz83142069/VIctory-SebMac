//! mac: slots made while mapped views enter and leave, many threads at once
//! (`VICTORY_MIRROR_VIEW_NOLOCK=1`, `crate::metal::memory::wrap_slice`).
//!
//! Why: with the switch a view enters while slots are being made, and one
//! order of steps between the two lost slots (run bd_w of 14 Dec 2026; the
//! test of each step is in `super::tests`). A second such order would show
//! as a GPU address fault only once in many runs of the game. Here the same
//! code runs in short bursts under threads that do nothing else: in each
//! burst every slot is made anew while views enter and leave, then all
//! threads stand still and every slot is looked at before anything makes it
//! again: it names the place its view's memory has now, or nothing, and a
//! slot that names nothing while its view is in is marked to be made again.
//!
//! The look comes before any further making on purpose: a slot lost in a
//! burst is mended by the next making of it, and a look after that sees
//! nothing (the first form of this test made slots without pause and passed
//! on the order of steps that lost them in the game). And there are more
//! threads than cores on purpose: the steps in question are nanoseconds
//! apart, and another thread gets between them only when the one making the
//! slot is taken off its core there.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::*;
use crate::metal::memory::{VIEW_NOLOCK_TEST, unwrap_deferred, wrap_slice};

/// A mapped view's bytes, the views, and the heap's slots.
const VIEW_BYTES: usize = 1 << 16;
const N_VIEWS: usize = 32;
const N_SLOTS: u32 = 2048;
/// Threads that enter views in a burst (each its own views), one that
/// takes views out, threads that make slots (each its own slots), one that
/// makes the forgotten slots, as the submitting thread does; and threads
/// that only spin, so that there are more threads than cores.
const MAPPERS: usize = 2;
const MAKERS: usize = 6;
const WORKERS: usize = MAPPERS + 1 + MAKERS + 1;
const BURNERS: usize = 6;
/// How long the run without the switch lasts, and how many times as long
/// the run with it.
const RUN: Duration = Duration::from_secs(6);
const WITH_SWITCH_TIMES: u32 = 5;

/// A slot's view record in one of the two tables: its key, the view its
/// memory is in, where in the view, and its bytes.
#[derive(Clone, Copy)]
struct Record {
    key: u64,
    view: usize,
    offset: u64,
    bytes: u64,
}

/// What the looks found, for the test's line.
#[derive(Default)]
struct Seen {
    looks: u64,
    made: u64,
    null: u64,
    forgotten: u64,
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Spins a little: spreads a thread's steps over a burst.
fn spin(turns: u64) {
    for _ in 0..turns {
        std::hint::spin_loop();
    }
}

/// One run: bursts for `lasts`, every slot looked at after each; then every
/// slot made once more with all views as they are. Returns the slots wrong
/// (the first 12 described), the counts, the bursts and the views entered
/// in them.
fn run(m: &crate::metal::Metal, nolock: bool, lasts: Duration) -> (u64, Vec<String>, Seen, u64, u64) {
    // SAFETY: fresh allocations of ours; the views' addresses are reserved only (nothing reads them here).
    let alloc = |bytes: usize, kind| unsafe { VirtualAlloc(std::ptr::null(), bytes, kind, PAGE_READWRITE) } as u64;
    let commit = MEM_RESERVE | MEM_COMMIT;
    let (backing, views) = (alloc(N_VIEWS * VIEW_BYTES, commit), alloc(N_VIEWS * VIEW_BYTES, MEM_RESERVE));
    let tables = [alloc(N_SLOTS as usize * 16, commit), alloc(N_SLOTS as usize * 16, commit)];
    assert!(backing != 0 && views != 0 && tables[0] != 0 && tables[1] != 0);
    // The physical pages' buffer: every view is a 64 KiB piece of it.
    let section = m.wrap(backing as *const u8, N_VIEWS * VIEW_BYTES).expect("a buffer over the pages");
    let (handle, gpu) = (section.handle, section.gpu);
    // Two tables of view records, a constant buffer view a slot: a slot's
    // memory is in one view by the first table and in another by the second.
    let mut records = Vec::with_capacity(N_SLOTS as usize);
    for slot in 0..N_SLOTS as usize {
        let row = (slot / N_VIEWS) as u64;
        let places = [(slot % N_VIEWS, 0x100 + (row % 128) * 256, 256u32), ((slot * 3 + 1) % N_VIEWS, 0x8000 + (row % 64) * 128, 128u32)];
        let mut both = [Record { key: 0, view: 0, offset: 0, bytes: 0 }; 2];
        for (t, (view, offset, bytes)) in places.into_iter().enumerate() {
            let address = views + (view * VIEW_BYTES) as u64 + offset;
            let [i, generation] = super::super::inline::words(&View::Constant(address, bytes), false).expect("named whole");
            // SAFETY: inside the table, 16 bytes a record.
            unsafe { ((tables[t] + slot as u64 * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
            both[t] = Record { key: u64::from(generation) << 32 | u64::from(i), view, offset, bytes: u64::from(bytes) };
        }
        records.push(both);
    }
    let heap = MetalHeap::new(false, N_SLOTS).expect("a view heap");
    // Where in the pages each view is now, plus one (0: it is out).
    let mapped: Vec<AtomicU64> = (0..N_VIEWS).map(|_| AtomicU64::new(0)).collect();
    // Held over a view's entering or leaving and the note of where it is.
    let view_locks: Vec<std::sync::Mutex<()>> = (0..N_VIEWS).map(|_| std::sync::Mutex::new(())).collect();
    // The burst's number (a thread works once for each), the threads done
    // with it, and the end.
    let (burst, done, stop) = (AtomicU64::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    // The makers done with the burst: the other threads work until all are.
    let makers_done = AtomicUsize::new(0);
    let (entered, wrong_slots) = (AtomicU64::new(0), AtomicU64::new(0));
    let null = pages::null_gpu(false);
    // The place a record's memory has now.
    let place = |r: &Record| -> Option<(u64, u64)> {
        let at = mapped[r.view].load(Ordering::SeqCst);
        (at != 0).then(|| (gpu + (at - 1) + r.offset, r.bytes))
    };
    // A view enters at one of two places of the pages (over itself while it
    // is in: taken out first, the exclusive way), or leaves.
    let enter = |view: usize, there: bool| {
        let offset = if there { view } else { (view + N_VIEWS / 2) % N_VIEWS } * VIEW_BYTES;
        wrap_slice(views as usize + view * VIEW_BYTES, VIEW_BYTES, handle, offset, gpu + offset as u64);
        mapped[view].store(offset as u64 + 1, Ordering::SeqCst);
    };
    let leave = |view: usize| {
        let _ = unwrap_deferred(views as usize + view * VIEW_BYTES, VIEW_BYTES);
        mapped[view].store(0, Ordering::SeqCst);
    };
    // Every slot, all threads still: what is wrong with it, if anything.
    // `settled`: every slot was just made from the first table.
    let look = |settled: bool, wrong: &mut Vec<String>, seen: &mut Seen| {
        seen.looks += 1;
        for slot in 0..N_SLOTS as usize {
            let key = heap.keys[slot].load(Ordering::Acquire);
            // SAFETY: inside the heap's entries.
            let e = unsafe { heap.entries.add(slot).read() };
            let is_null = e.gpu == null && e.metadata == 0;
            let of = if settled { records[slot][..1].iter().find(|r| r.key == key) } else { records[slot].iter().find(|r| r.key == key) };
            let why = match of {
                // Made from this record: its view's place now, or nothing where the view is out.
                Some(r) => match (place(r), is_null) {
                    (None, true) => {
                        seen.null += 1;
                        None
                    }
                    (None, false) => Some("names memory of a view that left"),
                    (Some(_), true) => Some("names nothing though its view is in and nothing marks it to be made again"),
                    (Some(now), false) if now == (e.gpu, e.metadata) => {
                        seen.made += 1;
                        None
                    }
                    (Some(_), false) => Some("names a place its view no longer has"),
                },
                None if settled => Some("was not made from its record"),
                // Marked to be made again (or never made): nothing, or what it
                // was made from before the mark, if that view is still there.
                None => {
                    seen.forgotten += u64::from(key == FORGOTTEN_KEY);
                    let still_there = records[slot].iter().any(|r| place(r) == Some((e.gpu, e.metadata)));
                    (!is_null && !still_there).then_some("is marked to be made again and names memory of a view that left")
                }
            };
            wrong_slots.fetch_add(u64::from(why.is_some()), Ordering::Relaxed);
            if let Some(why) = why
                && wrong.len() < 12
            {
                let views_now: Vec<u64> = records[slot].iter().map(|r| mapped[r.view].load(Ordering::SeqCst)).collect();
                wrong.push(format!(
                    "look {} slot {slot} {why}: key {key:#x} (records {:#x}, {:#x}), entry gpu {:#x} bytes {}, its views' places+1 {views_now:x?}, section {gpu:#x}",
                    seen.looks, records[slot][0].key, records[slot][1].key, e.gpu, e.metadata
                ));
            }
        }
    };
    // A thread's wait for the next burst: its number, or none at the end.
    let wait = |last: u64| -> Option<u64> {
        loop {
            let now = burst.load(Ordering::SeqCst);
            if now != last {
                return Some(now);
            }
            if stop.load(Ordering::SeqCst) {
                return None;
            }
            std::thread::yield_now();
        }
    };
    VIEW_NOLOCK_TEST.store(nolock, Ordering::Relaxed);
    // The threads stand now and then between the steps in question (`stall_point`).
    STALLS_TEST.store(true, Ordering::Relaxed);
    let (mut wrong, mut seen) = (Vec::new(), Seen::default());
    std::thread::scope(|s| {
        // Threads that only spin: with more threads than cores a maker is
        // taken off its core between any two of its steps, as in the game.
        for _ in 0..BURNERS {
            let stop = &stop;
            s.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    spin(10_000);
                }
            });
        }
        for mapper in 0..MAPPERS {
            let (wait, enter, mapped, done, entered, makers_done, view_locks) = (&wait, &enter, &mapped, &done, &entered, &makers_done, &view_locks);
            s.spawn(move || {
                let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ ((mapper as u64 + 1) << 32);
                let mut last = 0;
                while let Some(now) = wait(last) {
                    last = now;
                    // While the makers work, its views that are out enter,
                    // one at a time with a pause between: never over a view
                    // that is in, so with the switch it never waits.
                    while makers_done.load(Ordering::SeqCst) != MAKERS {
                        spin(next(&mut rng) % 400_000);
                        let view = (next(&mut rng) as usize % (N_VIEWS / MAPPERS)) * MAPPERS + mapper;
                        let Ok(_own) = view_locks[view].try_lock() else { continue };
                        if mapped[view].load(Ordering::SeqCst) == 0 {
                            enter(view, next(&mut rng).is_multiple_of(2));
                            entered.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        {
            let (wait, enter, leave, mapped, done, makers_done, view_locks) = (&wait, &enter, &leave, &mapped, &done, &makers_done, &view_locks);
            s.spawn(move || {
                let mut rng = 0x6a09_e667_f3bc_c909u64;
                let mut last = 0;
                while let Some(now) = wait(last) {
                    last = now;
                    // While the makers work, a view that is in leaves, or one
                    // time in four enters anew over itself (both the
                    // exclusive way, waiting for the makers' batches).
                    while makers_done.load(Ordering::SeqCst) != MAKERS {
                        spin(next(&mut rng) % 50_000);
                        let view = next(&mut rng) as usize % N_VIEWS;
                        let _own = view_locks[view].lock().unwrap_or_else(|e| e.into_inner());
                        if mapped[view].load(Ordering::SeqCst) != 0 {
                            if next(&mut rng).is_multiple_of(4) {
                                enter(view, next(&mut rng).is_multiple_of(2));
                            } else {
                                leave(view);
                            }
                        }
                    }
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        for maker in 0..MAKERS {
            let (wait, heap, done, makers_done) = (&wait, &heap, &done, &makers_done);
            s.spawn(move || {
                let per = N_SLOTS / MAKERS as u32;
                let (first, last_slot) = (maker as u32 * per, if maker + 1 == MAKERS { N_SLOTS } else { (maker as u32 + 1) * per });
                let mut last = 0;
                while let Some(now) = wait(last) {
                    last = now;
                    // Every slot of its own anew by this burst's table, then
                    // those marked meanwhile.
                    let table = tables[(now % 2) as usize];
                    heap.sync_ranges(&[(first, last_slot)], table, 16);
                    heap.sync_ranges(&[(first, last_slot)], table, 16);
                    makers_done.fetch_add(1, Ordering::SeqCst);
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        {
            let (wait, heap, done, makers_done) = (&wait, &heap, &done, &makers_done);
            s.spawn(move || {
                let mut rng = 0x2545_f491_4f6c_dd1du64;
                let mut last = 0;
                while let Some(now) = wait(last) {
                    last = now;
                    while makers_done.load(Ordering::SeqCst) != MAKERS {
                        spin(next(&mut rng) % 50_000);
                        heap.sync_forgotten(tables[(now % 2) as usize], 16);
                    }
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        let mut rng = 0x1234_5678_9abc_def1u64;
        let began = Instant::now();
        while began.elapsed() < lasts {
            // All threads stand still. About half of the views that are in
            // leave, so that the burst's makers find slots with no view and
            // its mappers have views to enter.
            for view in 0..N_VIEWS {
                if mapped[view].load(Ordering::SeqCst) != 0 && next(&mut rng).is_multiple_of(2) {
                    leave(view);
                }
            }
            makers_done.store(0, Ordering::SeqCst);
            burst.fetch_add(1, Ordering::SeqCst);
            while done.load(Ordering::SeqCst) != WORKERS {
                std::thread::yield_now();
            }
            done.store(0, Ordering::SeqCst);
            look(false, &mut wrong, &mut seen);
        }
        stop.store(true, Ordering::SeqCst);
    });
    STALLS_TEST.store(false, Ordering::Relaxed);
    // All threads done: every slot made from the first table, views as they are.
    heap.sync_forgotten(tables[0], 16);
    heap.sync_ranges(&[(0, N_SLOTS)], tables[0], 16);
    heap.sync_forgotten(tables[0], 16);
    look(true, &mut wrong, &mut seen);
    VIEW_NOLOCK_TEST.store(false, Ordering::Relaxed);
    for view in 0..N_VIEWS {
        let _ = unwrap_deferred(views as usize + view * VIEW_BYTES, VIEW_BYTES);
    }
    drop(heap);
    m.release(handle);
    for at in [backing, views, tables[0], tables[1]] {
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
    (wrong_slots.load(Ordering::Relaxed), wrong, seen, burst.load(Ordering::Relaxed), entered.load(Ordering::Relaxed))
}

/// Run alone (`--ignored`): it turns the switch on for the process, loads
/// every core, and lasts twice [`RUN`].
#[test]
#[ignore = "a stress run of 12 s that turns VICTORY_MIRROR_VIEW_NOLOCK on for the process and loads every core: run alone"]
fn slots_made_while_views_enter_and_leave_name_no_view_that_left() {
    let name = "slots_made_while_views_enter_and_leave_name_no_view_that_left";
    let Some(m) = crate::metal::metal() else {
        println!("SKIPPED {name}: no Metal bridge");
        return;
    };
    let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let mut failed = Vec::new();
    for nolock in [false, true] {
        let lasts = if nolock { RUN * WITH_SWITCH_TIMES } else { RUN };
        let (wrong, first, seen, bursts, entered) = run(m, nolock, lasts);
        println!(
            "{name}: switch {}: {} s, {bursts} bursts, {entered} views entered in them, {} looks; slots seen made {}, null with their view out {}, marked {}; wrong {wrong}",
            if nolock { "on" } else { "off" },
            lasts.as_secs(),
            seen.looks,
            seen.made,
            seen.null,
            seen.forgotten,
        );
        assert!(bursts > 100 && entered > 100, "switch {nolock}: the threads hardly ran ({bursts} bursts, {entered} views entered)");
        assert!(seen.made > 0 && seen.null > 0, "switch {nolock}: the looks never saw a slot made, or never one waiting");
        if wrong != 0 {
            failed.push(format!("switch {nolock}: {wrong} slots wrong, the first:\n{}", first.join("\n")));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
