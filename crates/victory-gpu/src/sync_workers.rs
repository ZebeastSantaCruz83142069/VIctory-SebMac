//! mac: how many of rayon's workers a heap sync shares its changed slots
//! among: up to [`MOST`].
//!
//! The heap sync before a submission (`descriptor::sync`) makes the slots
//! the title's stores report (the told path) and the slots its writes
//! touched (the written path) on up to 6 of rayon's workers.
//! (`VICTORY_MIRROR_SYNC_WORKERS=<1-6>`, a lower limit, is gone: F-201, it
//! gave longer tails while streaming; back from fbb7e8c7.)

#![cfg_attr(not(windows), allow(dead_code))]

/// The most workers a heap sync shares slots among.
pub(crate) const MOST: usize = 6;

/// The workers a heap sync shares its slots among: rayon's, at most
/// [`MOST`], at least 1 (1: on the calling thread alone). rayon is a
/// Windows dependency of this crate.
#[cfg(windows)]
pub(crate) fn workers() -> usize {
    rayon::current_num_threads().clamp(1, MOST)
}

/// `VICTORY_HEAP_SYNC_PRIORITY` (off by default): the shares of a heap sync
/// are made by workers of their own at that priority instead of rayon's:
/// `1` above normal (level with the DirectStorage workers under
/// `VICTORY_THREAD_PRIORITY=ds`), `2` highest (level with the submitting
/// thread, `VICTORY_METAL_HIGH_PRIORITY=1`).
///
/// Why: the submitting thread, at highest, sleeps until those shares are made.
/// rayon's workers are at normal, under the ten DirectStorage workers: while
/// the city streams in, the frame waits for threads that are kept off the
/// cores (a slot then takes 0.95 us instead of 0.66). Their own, not rayon's
/// raised: what else runs on rayon's (detiling, say) stays where it was.
///
/// `A/B`: the two take turns, 20 s each, so that one drive measures both.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse(value: &str) -> (u8, u8) {
    let mut sides = value.split('/').map(|v| v.trim().parse::<u8>().unwrap_or(0).min(2));
    let first = sides.next().unwrap_or(0);
    (first, sides.next().unwrap_or(first))
}

/// The priority wanted now (0: rayon's own workers make the shares).
#[cfg(windows)]
fn level() -> u8 {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::Instant;
    static SIDES: OnceLock<((u8, u8), Instant)> = OnceLock::new();
    static LAST: AtomicU8 = AtomicU8::new(u8::MAX);
    let &((a, b), since) = SIDES.get_or_init(|| {
        let sides = parse(&std::env::var("VICTORY_HEAP_SYNC_PRIORITY").unwrap_or_default());
        if sides != (0, 0) {
            tracing::info!(level = sides.0, other = sides.1, "VICTORY_HEAP_SYNC_PRIORITY: a heap sync's own workers, at above normal (1) or highest (2)");
        }
        (sides, Instant::now())
    });
    if a == b {
        return a;
    }
    let now = if since.elapsed().as_secs() / 20 % 2 == 0 { a } else { b };
    if LAST.swap(now, Ordering::Relaxed) != now {
        tracing::info!(level = now, "VICTORY_HEAP_SYNC_PRIORITY: side");
    }
    now
}

/// As many workers as a sync has shares, at `level` (1 or 2).
#[cfg(windows)]
fn at_priority(level: u8) -> Option<rayon::ThreadPool> {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    };
    let priority = if level > 1 { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL };
    let made = rayon::ThreadPoolBuilder::new()
        .num_threads(workers())
        .thread_name(|i| format!("victory heap sync {i}"))
        .start_handler(move |_| {
            // SAFETY: a plain call on our own thread.
            if unsafe { SetThreadPriority(GetCurrentThread(), priority) } == 0 {
                tracing::warn!("VICTORY_HEAP_SYNC_PRIORITY: SetThreadPriority failed");
            }
        })
        .build();
    match made {
        Ok(pool) => Some(pool),
        Err(error) => {
            tracing::warn!(%error, "VICTORY_HEAP_SYNC_PRIORITY: could not start the workers; rayon's make the shares");
            None
        }
    }
}

/// One dedicated pool for both blocking and caller-assisted heap syncs.
/// Choose the configured side once per batch. Fall back to Rayon if unavailable.
#[cfg(windows)]
pub(crate) fn selected_pool() -> Option<&'static rayon::ThreadPool> {
    static OWN: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    let level = level();
    (level > 0).then(|| OWN.get_or_init(|| at_priority(level)).as_ref()).flatten()
}

/// Makes `f` of every one of `parts`, a share of a heap sync each, on rayon's
/// workers or the sync's own ([`parse`]); returns when all are made.
#[cfg(windows)]
pub(crate) fn share<T: Sync>(parts: &[T], f: impl Fn(&T) + Sync) {
    use rayon::prelude::*;
    match selected_pool() {
        Some(own) => own.install(|| parts.par_iter().for_each(&f)),
        None => parts.par_iter().for_each(&f),
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn the_priority_of_a_heap_syncs_workers_is_one_level_or_two_in_turn() {
        assert_eq!(parse(""), (0, 0));
        assert_eq!(parse("1"), (1, 1));
        assert_eq!(parse("2/0"), (2, 0));
        assert_eq!(parse("9"), (2, 2));
        assert_eq!(parse("x"), (0, 0));
    }

    /// Every share is made once, by a worker at the priority asked for; the
    /// thread that waits keeps its own, and rayon's workers theirs.
    #[cfg(windows)]
    #[test]
    fn a_heap_syncs_own_workers_make_every_share_once_at_their_priority() {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL};
        // SAFETY: a plain call on our own thread.
        let mine = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let before = mine();
        let own = super::at_priority(2).unwrap();
        let made: Vec<AtomicU32> = (0..40).map(|_| AtomicU32::new(0)).collect();
        own.install(|| {
            made.par_iter().for_each(|n| {
                assert_eq!(mine(), THREAD_PRIORITY_HIGHEST);
                n.fetch_add(1, Ordering::Relaxed);
            })
        });
        assert!(made.iter().all(|n| n.load(Ordering::Relaxed) == 1));
        assert_eq!(mine(), before);
        made.par_iter().for_each(|_| assert_eq!(mine(), THREAD_PRIORITY_NORMAL));

        // Without the switch rayon's make them, each once too.
        super::share(&made, |n| {
            n.fetch_add(1, Ordering::Relaxed);
        });
        assert!(made.iter().all(|n| n.load(Ordering::Relaxed) == 2));
    }
}
