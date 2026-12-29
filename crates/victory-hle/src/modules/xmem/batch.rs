//! Direct Metal page batches, adapted from Animacustoms/ZverDVD v0.6.5
//! (xmem::by_portions). Each portion reads and applies its sources in the
//! same bounded hold of the table. No page numbers or aliases are cached
//! across holds, and an original copy range is never split.
//!
//! Usual mapping handles overlapping copies, repeated destinations,
//! placeholders, unknown pages and calls needing individual diagnostics.

use super::*;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Off,
    On,
    Check,
}

static FAILED: AtomicBool = AtomicBool::new(false);

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    let asked = *MODE.get_or_init(|| match std::env::var("VICTORY_XMEM_BATCH").as_deref() {
        Ok("1") => Mode::On,
        Ok("check") => Mode::Check,
        _ => Mode::Off,
    });
    if asked == Mode::Off || FAILED.load(Ordering::Relaxed) || victory_gpu::physical_counts()
        || trail::on() || page_check::every().is_some()
    {
        Mode::Off
    } else {
        asked
    }
}

/// Only register the optional GPU callback when asked. Otherwise the queue
/// need not even gather its ranges.
pub fn batch_asked() -> bool {
    mode() != Mode::Off
}

type Range = (u64, u64, u64);

fn valid_range((to, from, len): Range) -> bool {
    let page = PAGE as u64;
    to != 0 && len != 0 && (to | from | len) % page == 0
        && to.checked_add(len).is_some() && from.checked_add(len).is_some()
}

/// Precondition: each range is valid. If the source of one range is a
/// destination, a copy in order might read a newly mapped page.
fn source_is_destination(ranges: &[Range]) -> bool {
    ranges.iter().any(|&(_, from, len)| {
        from != 0 && ranges.iter().any(|&(to, _, size)| from < to + size && to < from + len)
    })
}

/// Whole ranges only. A single large range goes to the usual mapper.
fn portion(ranges: &[Range]) -> (usize, usize) {
    let mut pages = 0;
    for (i, &(_, _, len)) in ranges.iter().enumerate() {
        let n = (len / PAGE as u64) as usize;
        if n > SCATTER_A_HOLD - pages {
            return (i, pages);
        }
        pages += n;
    }
    (ranges.len(), pages)
}

/// No batch has been started when returning None. Once started, fallback
/// only replays the current untouched portion, never an earlier mapping.
pub fn map_alias_many(mut ranges: &[Range]) -> Option<bool> {
    let mode = mode();
    if mode == Mode::Off || ranges.len() < 2 || !ranges.iter().copied().all(valid_range) {
        return None;
    }
    let mut ok = true;
    while !ranges.is_empty() {
        let (n, pages) = portion(ranges);
        let (part, rest) = ranges.split_at(n.max(1));
        ranges = rest;
        if n > 1 && !FAILED.load(Ordering::Relaxed) && !source_is_destination(part) {
            let _timed = victory_gpu::metal_title_mapping_copy(pages);
            let mut physical = physical();
            let entries: Option<Vec<_>> = part.iter().flat_map(|&(to, from, len)| {
                (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, from as usize, k))
            }).map(|(at, from, k)| {
                let want = if from == 0 { None } else { Some(slice_at(&physical, from + k)?) };
                Some((at, want))
            }).collect();
            if let Some(done) = entries.and_then(|entries| apply(&mut physical, entries, mode)) {
                ok &= done;
                continue;
            }
        }
        for &(to, from, len) in part {
            ok &= map_alias(to, from, len);
        }
    }
    Some(ok)
}

pub(super) fn scatter(
    physical: &mut Physical,
    addresses: &[*mut c_void],
    pages: Option<&[usize]>,
    mode: Mode,
) -> Option<bool> {
    if mode == Mode::Off || addresses.len() < 2 || FAILED.load(Ordering::Relaxed) {
        return None;
    }
    let entries = addresses.iter().enumerate().map(|(k, &at)| {
        let want = match pages.map_or(0, |pages| pages[k]) {
            0 => None,
            page => Some(physical.pages.get(&page)?.clone()),
        };
        Some((at as usize, want))
    }).collect::<Option<Vec<_>>>()?;
    apply(physical, entries, mode)
}

type Entry = (usize, Option<Slice>);

fn already(physical: &Physical, (at, want): &Entry) -> bool {
    key_at(physical, *at) == want.as_ref().map(|slice| slice.key(0))
}

fn verified(physical: &Physical, entry: &Entry) -> bool {
    already(physical, entry) && entry.1.as_ref().is_none_or(|slice| {
        physical.shown.get(&slice.key(0)).is_some_and(|shown| shown.contains(&entry.0))
    })
}

/// All entries are sorted, direct and distinct. Group only addresses in
/// the same reservation, even where two reservations happen to touch.
fn run(entries: &[Entry], same_section: bool) -> usize {
    let (at, first) = &entries[0];
    let mut n = 1;
    while n < entries.len() && at.checked_add(n * PAGE) == Some(entries[n].0) {
        match (first, &entries[n].1) {
            (None, None) => {}
            (Some(a), Some(b)) if !same_section
                || (Arc::ptr_eq(&a.section, &b.section) && a.index + n == b.index) => {}
            _ => break,
        }
        n += 1;
    }
    if n > 1 && !in_direct_reservation(*at, n * PAGE) { 1 } else { n }
}

fn apply(physical: &mut Physical, mut entries: Vec<Entry>, mode: Mode) -> Option<bool> {
    if entries.iter().any(|(at, want)| {
        at % PAGE != 0 || !in_direct_reservation(*at, PAGE)
            || want.as_ref().is_some_and(|slice| slice.section.metal.is_none())
    }) {
        return None;
    }
    entries.sort_unstable_by_key(|e| e.0);
    if entries.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    let check = (mode == Mode::Check).then(|| entries.clone());
    entries.retain(|entry| !already(physical, entry));
    // Release only the views actually changing, under the same table lock.
    // The existing unmap/map routines record and wait on the Metal serials.
    if entries.len() > 1 && victory_gpu::metal_release_together() {
        let mut hit: Vec<_> = entries.iter().filter_map(|(at, _)| {
            let (&base, (len, _)) = physical.views.range(..=*at).next_back()?;
            (*at - base < *len).then_some(base)
        }).collect();
        hit.dedup();
        if hit.len() > 1 {
            release_ahead(physical, &hit);
        }
    }
    let mut rest = &entries[..];
    while let Some((at, want)) = rest.first() {
        let n = run(rest, false);
        unmap(physical, *at, n * PAGE, want.is_none());
        rest = &rest[n..];
    }
    restore_released(physical);
    let mut rest = &entries[..];
    while let Some((at, want)) = rest.first() {
        let n = run(rest, true);
        if let Some(first) = want
            && !map(physical, *at, n * PAGE, first.clone())
        {
            // The old mappings have already left the table. No stale page
            // may stay visible even when a native remap fails mid-portion.
            for (at, want) in rest {
                if want.is_some() {
                    // SAFETY: validated direct reservations, table still held.
                    unsafe { victory_gpu::metal_detach_view(*at, PAGE) };
                }
            }
            FAILED.store(true, Ordering::Relaxed);
            return Some(false);
        }
        rest = &rest[n..];
    }
    if let Some(check) = check {
        let wrong = check.iter().filter(|entry| !verified(physical, entry)).count();
        if wrong != 0 {
            FAILED.store(true, Ordering::Relaxed);
            tracing::error!(wrong, "VICTORY_XMEM_BATCH=check failed, disabling batched mapping");
            return Some(false);
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_portions_are_bounded_without_splitting_ranges() {
        let p = PAGE as u64;
        let full = SCATTER_A_HOLD as u64 * p;
        let spans = [(p, 0, full - p), (full, 0, p), (2 * full, p, full + p)];
        assert!(spans.iter().copied().all(valid_range));
        assert_eq!(portion(&spans), (2, SCATTER_A_HOLD));
        assert_eq!(portion(&spans[1..]), (1, 1));
        assert_eq!(portion(&spans[2..]), (0, 0));
        for invalid in [(0, p, p), (p, 0, 0), (p + 1, 0, p), (p, 1, p), (p, p, p - 1),
            (0u64.wrapping_sub(p), 0, p), (p, 0u64.wrapping_sub(p), p)]
        {
            assert!(!valid_range(invalid));
        }
    }

    #[test]
    fn copy_source_hazards_include_unmaps_and_the_interior_of_ranges() {
        let p = PAGE as u64;
        assert!(source_is_destination(&[(p, 0, 3 * p), (6 * p, 3 * p, p)]));
        assert!(source_is_destination(&[(6 * p, p, 2 * p), (2 * p, 0, p)]));
        assert!(source_is_destination(&[(p, p, p)]));
        assert!(!source_is_destination(&[(p, 0, p), (3 * p, 2 * p, p)]));
    }

    #[test]
    fn absent_sources_cannot_remove_previous_mappings() {
        let mut table = Physical::default();
        let addresses = [PAGE as *mut c_void, (2 * PAGE) as *mut c_void];
        assert_eq!(scatter(&mut table, &addresses, Some(&[0, FIRST_PAGE]), Mode::Check), None);
        assert!(table.released.is_empty());
    }
}
