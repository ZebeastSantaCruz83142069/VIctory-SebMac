//! mac (`VICTORY_HAIR_TABLES=1`, off by default): the hair's colour rows read
//! as their copy is recorded.
//!
//! The title fills two small textures from a buffer every frame, a row a
//! character's hair, and the rows' places change as characters come and go.
//! It may write the buffer again for its next frame before our command list
//! runs, and the copy, which the GPU makes from title memory as it runs
//! (`crate::list::metal`, `copy_region_inner`), then takes the next frame's
//! rows with this frame's places: hair flashes in another colour. With the
//! switch the rows are read on the recording thread, into memory of the
//! list's own, and the copy takes them from there.
//!
//! The hair's resolve names the two textures in its descriptor table
//! ([`note`]); a copy into either after that is read so. With the switch off
//! none is ever named, and every copy is as it was.
//!
//! From vodka-macos 31c12b6, 2d2073b and 67ab19f (GPL-3.0,
//! `crates/larp-gpu/src/hairtables.rs`; its #4932, larpcity/larp#3450).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock};

/// The hair resolve's programs (`CS_ResolveToGBufferTiled_0` to `_7`).
const RESOLVE: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// Where the resolve's first table (root slot 0) holds their views, in bytes.
pub(crate) const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];

/// Whether the switch is on.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_HAIR_TABLES");
        if on {
            tracing::info!("VICTORY_HAIR_TABLES=1: the hair's colour rows are read as their copy is recorded, once a hair resolve has named their textures");
        }
        on
    })
}

/// The two textures, as the last resolve named them (0: none yet).
///
/// [`Tables::holds`] takes no lock (every copy into a texture asks).
/// [`Tables::note_with`] and [`Tables::forget`] go through `lock` and
/// `forgets`, so that a texture looked up right before its release is never
/// named after it.
struct Tables {
    slots: [AtomicUsize; 2],
    forgets: AtomicU64,
    lock: Mutex<()>,
}

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Tables {
        Tables { slots: [const { AtomicUsize::new(0) }; 2], forgets: AtomicU64::new(0), lock: Mutex::new(()) }
    }

    /// The textures `read` finds (none: the one known stays), looked up
    /// outside our lock (the descriptors have their own) and named only if no
    /// resource was released meanwhile. What was found.
    fn note_with(&self, mut read: impl FnMut() -> [Option<usize>; 2]) -> [Option<usize>; 2] {
        for _ in 0..2 {
            let before = self.forgets.load(Acquire);
            let found = read();
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.forgets.load(Acquire) != before {
                continue;
            }
            for (table, resource) in self.slots.iter().zip(found) {
                if let Some(resource) = resource {
                    table.store(resource, Release);
                }
            }
            return found;
        }
        [None; 2]
    }

    fn holds(&self, resource: usize) -> bool {
        resource != 0 && self.slots.iter().any(|t| t.load(Relaxed) == resource)
    }

    /// The title released `resource`: a new object at its address is not a
    /// table until a resolve names it.
    fn forget(&self, resource: usize) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.forgets.fetch_add(1, Release);
        for table in &self.slots {
            if table.load(Relaxed) == resource {
                table.store(0, Release);
            }
        }
    }
}

/// Which of the hair resolve's programs `hash` is.
fn resolve(hash: &str) -> Option<usize> {
    RESOLVE.iter().position(|&h| h == hash)
}

/// The compute program `hash` runs, with the views `read` finds at
/// [`VIEWS_AT`]: if it is a hair resolve, they are the two textures. The log
/// says once for each of the eight whether both were found.
pub(crate) fn note(hash: &str, read: impl FnMut() -> [Option<usize>; 2]) {
    let Some(k) = resolve(hash) else { return };
    let found = TABLES.note_with(read);
    /// For each program: whether it was said to have both, and to lack one.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let both = found.iter().all(Option::is_some);
    let bit = 1 << (2 * k + usize::from(!both));
    if SAID.load(Relaxed) & bit == 0 && SAID.fetch_or(bit, Relaxed) & bit == 0 {
        if both {
            tracing::info!(program = hash, "VICTORY_HAIR_TABLES: the fix is applied: the hair resolve names its two colour textures");
        } else {
            tracing::warn!(program = hash, ?found, "VICTORY_HAIR_TABLES: the hair resolve's table does not name both colour textures, NOT applied for what is missing");
        }
    }
}

/// The title released the object `resource` (`crate::resource`).
pub(crate) fn forget(resource: usize) {
    if resource != 0 && on() {
        TABLES.forget(resource);
    }
}

/// Whether a copy from a buffer into the texture `resource` is of the hair's
/// colour rows, to be read as it is recorded.
pub(crate) fn read_at_recording(resource: usize) -> bool {
    TABLES.holds(resource)
}

/// A copy of the hair's colour rows was recorded: read then (`read`), or,
/// where the title's memory could not be read or no memory was to be had,
/// left to the GPU as without the switch. Each said once.
pub(crate) fn recorded(read: bool, bytes: u64) {
    static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    SAID[usize::from(read)].call_once(|| {
        if read {
            tracing::info!(bytes, "VICTORY_HAIR_TABLES: colour rows read as their copy is recorded");
        } else {
            tracing::warn!(bytes, "VICTORY_HAIR_TABLES: colour rows could not be read as their copy is recorded: the copy is made as without the switch");
        }
    });
}

/// Names `resource` as a table for a test, until [`unname`].
#[cfg(test)]
pub(crate) fn name(resource: usize) {
    TABLES.note_with(|| [Some(resource), None]);
}

#[cfg(test)]
pub(crate) fn unname(resource: usize) {
    TABLES.forget(resource);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_textures_the_last_resolve_named_are_tables() {
        let tables = Tables::new();
        // Before the first resolve none is, the null object neither.
        assert!(!tables.holds(0) && !tables.holds(0x10));
        tables.note_with(|| [Some(0x10), Some(0x20)]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        // A view that is missing leaves the one known.
        tables.note_with(|| [None, None]);
        assert!(tables.holds(0x10) && tables.holds(0x20));
        // Made again by the title: the new one, and no longer the old.
        tables.note_with(|| [Some(0x40), None]);
        assert!(tables.holds(0x40) && !tables.holds(0x10));
    }

    #[test]
    fn a_released_table_is_forgotten_and_only_it() {
        let tables = Tables::new();
        tables.note_with(|| [Some(0x10), Some(0x20)]);
        tables.forget(0x10);
        assert!(!tables.holds(0x10) && tables.holds(0x20));
        tables.forget(0x30);
        assert!(tables.holds(0x20));
        tables.note_with(|| [Some(0x10), None]);
        assert!(tables.holds(0x10) && tables.holds(0x20));
    }

    #[test]
    fn a_texture_released_while_it_was_looked_up_is_not_named() {
        let tables = Tables::new();
        let mut calls = 0;
        tables.note_with(|| {
            calls += 1;
            if calls == 1 {
                tables.forget(0x90);
                [Some(0x90), Some(0xa0)]
            } else {
                [None, Some(0xa0)]
            }
        });
        assert_eq!(calls, 2);
        assert!(!tables.holds(0x90) && tables.holds(0xa0));
        // Releases at both looks: nothing is named.
        tables.note_with(|| {
            tables.forget(0xb0);
            [Some(0xb0), None]
        });
        assert!(!tables.holds(0xb0));
    }

    #[test]
    fn the_resolve_is_told_by_its_whole_hash() {
        assert!(RESOLVE.iter().enumerate().all(|(k, h)| h.len() == 16 && resolve(h) == Some(k)));
        assert!(resolve("1c81").is_none() && resolve("").is_none());
        // Another program names nothing, whatever its table holds.
        note("9a33a94e28209a2f", || unreachable!("not a hair resolve"));
    }
}
