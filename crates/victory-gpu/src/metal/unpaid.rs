//! mac: memory the title unmaps while a write of ours to it is still to come
//! (`VICTORY_PAID_BEFORE_UNMAP`, on unless `0`; M2 of the 17 December bundle,
//! after macbox-gdk #268, cfec6bc, GPL-3.0).
//!
//! What a list writes at its end (4 or 8 bytes: `Segment::after`) and the
//! copies of textures into memory no wrap holds (`Segment::buffer_downloads`)
//! are stored by the completion thread once the GPU has run the list
//! (`queue::pay`), by title address. A title that unmapped that address
//! meanwhile, and mapped another physical page there, got the bytes in that
//! page. So an unmapping that meets such a write waits until it is made.
//! (The copies back of textures written by shaders need none: their ticket is
//! void once the page has changed, `crate::texback`.)
//!
//! The writes to come are `queue`'s list of what is pending: an entry goes
//! from it once it is paid, so that the wait is for the entries met to be
//! gone, not for a serial. They are looked for with `BUILDING` held alone,
//! which a submission holds shared from before it lists its writes, and
//! waited for with no lock of ours held. `victory-hle` unmaps with its
//! `physical` lock held, which the paying of a write never takes (nothing of
//! this crate can).
//!
//! Not closed, as before: a list recorded and not yet submitted is not in that
//! list of what is pending (it is held for a wait of the title's, or its
//! `ExecuteCommandLists` has not come). Its writes go by the address the title
//! named, to whatever is mapped there when the GPU has run it.
//!
//! A thread that pays or submits does not wait: it would wait for itself (it
//! lets go of lists' uploads, which unmaps them). Nor does anyone longer than
//! [`MOST`], with a warning.
//!
//! A line every 5 s, whatever the switch says.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The longest an unmapping waits.
pub(super) const MOST: Duration = Duration::from_secs(2);

/// Whether an unmapping waits (read and said once).
fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("VICTORY_PAID_BEFORE_UNMAP").is_ok_and(|v| v.trim() == "0");
        if !on {
            tracing::info!("VICTORY_PAID_BEFORE_UNMAP=0: an unmapping does not wait for our writes to that memory still to come");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// The switch for this thread's unmappings.
    pub(super) static TEST: Cell<Option<bool>> = const { Cell::new(None) };
}

thread_local! {
    /// How deep this thread is in what pays or submits.
    static PAYS: Cell<u32> = const { Cell::new(0) };
}

/// This thread pays, or submits, until this goes.
pub(super) struct Pays(());

impl Pays {
    pub(super) fn begin() -> Pays {
        PAYS.set(PAYS.get() + 1);
        Pays(())
    }
}

impl Drop for Pays {
    fn drop(&mut self) {
        PAYS.set(PAYS.get() - 1);
    }
}

/// The writes to come that an unmapping met: at an end of a list, copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Met {
    pub(super) marks: u64,
    pub(super) copies: u64,
}

static UNMAPPINGS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MET: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static WAITED: AtomicU64 = AtomicU64::new(0);
static WAITED_NS: AtomicU64 = AtomicU64::new(0);
static LONGEST_NS: AtomicU64 = AtomicU64::new(0);
static GAVE_UP: AtomicU64 = AtomicU64::new(0);
static OWN: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);

/// An unmapping was looked at; `met`: the writes to come it met. Whether it
/// is to wait for them.
pub(super) fn looked(met: Met) -> bool {
    UNMAPPINGS[0].fetch_add(1, Relaxed);
    if met == Met::default() {
        return false;
    }
    UNMAPPINGS[1].fetch_add(1, Relaxed);
    MET[0].fetch_add(met.marks, Relaxed);
    MET[1].fetch_add(met.copies, Relaxed);
    if PAYS.get() > 0 {
        OWN.fetch_add(1, Relaxed);
    } else if on() {
        return true;
    }
    LATE.fetch_add(met.marks + met.copies, Relaxed);
    false
}

/// An unmapping waited since `started`; `paid`: until the writes were made.
pub(super) fn waited(started: Instant, paid: bool) {
    let ns = started.elapsed().as_nanos() as u64;
    WAITED.fetch_add(1, Relaxed);
    WAITED_NS.fetch_add(ns, Relaxed);
    LONGEST_NS.fetch_max(ns, Relaxed);
    if !paid && GAVE_UP.fetch_add(1, Relaxed) < 10 {
        tracing::warn!(ms = ns as f64 / 1e6, "metal: an unmapping gave up waiting for our writes to that memory");
    }
}

/// `VICTORY_MARKS_CHECKED=1` (off by default): whether the mark of `bytes` (4
/// or 8) at `at` may be stored: its memory can be read. The kernel is asked,
/// by a copy of those bytes, so that a list submitted after the title let the
/// memory go (above, "Not closed") loses its mark and does not fault. The
/// store itself stays the one store it is: the title may be reading the word,
/// and a copy into it might come in halves, or be refused by a page that is
/// only guarded against writes. Memory mapped anew meanwhile is not told
/// apart. Without the switch, always.
pub(super) fn mark_lands(at: u64, bytes: usize) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_MARKS_CHECKED").as_deref() == Ok("1");
        if on {
            tracing::info!("VICTORY_MARKS_CHECKED=1: a list's marks go only to memory that is there");
        }
        on
    });
    !on || mark_lands_checked(at, bytes)
}

fn mark_lands_checked(at: u64, bytes: usize) -> bool {
    let mut old = [0u8; 8];
    MARKS[0].fetch_add(1, Relaxed);
    if matches!(bytes, 4 | 8) && at != 0 && at.checked_add(bytes as u64 - 1).is_some()
        && crate::host::read_into(at as *const u8, &mut old[..bytes])
    {
        return true;
    }
    MARKS[1].fetch_add(1, Relaxed);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 10 {
        tracing::warn!(bytes, "metal: a list's mark was left out: no memory there (VICTORY_MARKS_CHECKED=1)");
    }
    false
}

/// Marks asked for with the switch, and those left out.
static MARKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The line every 5 s; from the submitting thread (`queue::execute`).
pub(super) fn report() {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let frame = crate::frame::current();
    let frames = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let (since, from) = *last.get_or_insert((Instant::now(), frame));
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Some((Instant::now(), frame));
        frame.saturating_sub(from).max(1)
    };
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let (marks, out) = (take(&MARKS[0]), take(&MARKS[1]));
    if marks != 0 {
        tracing::info!("marks checked (5 s, {frames} frames; VICTORY_MARKS_CHECKED=1): {marks}, left out for want of memory {out}");
    }
    tracing::info!(
        "paid before unmap (5 s, {frames} frames; VICTORY_PAID_BEFORE_UNMAP={}): unmappings looked at {}, that met our writes to come {} \
         (marks of 4 or 8 bytes {}, copies {}); waited {} times, {:.3} ms a frame, the longest {:.1} ms, given up {}; not waited: on the threads that \
         pay {}; writes that went to memory unmapped {}",
        u8::from(on()),
        take(&UNMAPPINGS[0]),
        take(&UNMAPPINGS[1]),
        take(&MET[0]),
        take(&MET[1]),
        take(&WAITED),
        take(&WAITED_NS) as f64 / 1e6 / frames as f64,
        take(&LONGEST_NS) as f64 / 1e6,
        take(&GAVE_UP),
        take(&OWN),
        take(&LATE),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VICTORY_MARKS_CHECKED=1`: a mark goes to memory that is there, one
    /// guarded against writes too (whoever guards it answers the fault), and
    /// to none that is reserved alone.
    #[cfg(windows)]
    #[test]
    fn a_mark_goes_only_to_memory_that_is_there() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect};
        const BLOCK: usize = 64 << 10;
        // SAFETY: a fresh reservation of two blocks, the first committed; nothing else knows of it.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 2 * BLOCK, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert!(!VirtualAlloc(base.cast(), BLOCK, MEM_COMMIT, PAGE_READWRITE).is_null());
            let at = base as u64;
            assert!(!mark_lands_checked(0, 8) && !mark_lands_checked(u64::MAX - 1, 4));
            assert!(!mark_lands_checked(at, 0) && !mark_lands_checked(at, 2) && !mark_lands_checked(at, 16));
            assert!(!mark_lands_checked(at + BLOCK as u64 - 4, 8));
            assert!(mark_lands_checked(at, 8) && mark_lands_checked(at + 12, 4) && mark_lands_checked(at + BLOCK as u64 - 8, 8));
            assert!(!mark_lands_checked(at + BLOCK as u64, 8) && !mark_lands_checked(at + BLOCK as u64 + 0x100, 4));
            let mut was = 0;
            assert_ne!(VirtualProtect(base.cast(), BLOCK, PAGE_READONLY, &mut was), 0);
            assert!(mark_lands_checked(at, 8));
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
        if std::env::var("VICTORY_MARKS_CHECKED").is_err() {
            assert!(mark_lands(1, 8), "without the switch nothing is asked");
        }
    }
}
