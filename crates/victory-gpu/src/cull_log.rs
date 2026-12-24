//! mac: `VICTORY_CULL_LOG=1` (off by default), log only: how full the title's
//! lists of culling work get.
//!
//! The title's instance programs (`CS_Tree_BatchCull` and the others of
//! [`LISTERS`]) append one record for up to 64 meshlets to a shared list, its
//! place reserved by an atomic add on the group count of the culling dispatch
//! that will read it, and add their meshlets to a count per draw.
//! `CS_AllocBatchCSCullOutput` then gives each draw its place in the culling's
//! output from a counter all draws share. Neither is bounded: past the list's
//! end the stores are dropped while the count goes on, and a draw whose place
//! would lie past the output's end gets none, so none of it is drawn. Either
//! way pieces of the scene are missing for a frame, and no log says so.
//!
//! With the switch both counts are copied to memory of ours when the GPU has
//! them: the group count before the culling dispatch that reads it, the shared
//! counter after the program that gives the places. At each frame line there is
//! a line for each list and output: the most a dispatch asked for since the
//! last line, the room there is, and how many asked for more. Nothing the title
//! reads changes; each copy costs a change of encoder.

// Reached from the Metal lists, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

const NAME: &str = "VICTORY_CULL_LOG";

/// The programs that fill the lists.
const LISTERS: [(&str, &str); 9] = [
    ("55679a0547649d0b", "tree"),
    ("7c9a6a83826cdfac", "tree, valid instances"),
    ("21f7ad7863620328", "tree, invalid instances"),
    ("89d08e561897d4e5", "tree, impostors"),
    ("17af15c4015cb4b6", "prop"),
    ("42f717f1b4d18e94", "simple"),
    ("1c4b3c0547e3e6fa", "super-low"),
    ("9209777e8face9dd", "grass"),
    ("2b4d837bac705f57", "grass, impostors"),
];

/// `CS_AllocBatchCSCullOutput`.
const PLACES: &str = "b83629b90cd2b7bc";

/// Where a lister's table has its group count and its list, in bytes, and the
/// bytes of a record.
const COUNT_AT: u32 = 0x20;
const LIST_AT: u32 = 0x40;
const RECORD: u64 = 16;

/// Whether the switch is on, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on(NAME);
        if on {
            tracing::info!("{NAME}=1: how full the title's culling lists get is logged at each frame line; nothing else changes");
        }
        on
    })
}

/// What a dispatch of a program is to this log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// Fills lists: its short name.
    Lister(&'static str),
    /// Gives the draws their places in the output.
    Places,
}

pub(crate) fn role(hash: &str) -> Option<Role> {
    if hash == PLACES {
        return Some(Role::Places);
    }
    LISTERS.iter().find(|(h, _)| *h == hash).map(|&(_, name)| Role::Lister(name))
}

/// A writable buffer of a dispatch: its table's root parameter, its place in
/// that table in bytes, and the title memory it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Buffer {
    pub(crate) slot: u8,
    pub(crate) at: u32,
    pub(crate) va: u64,
    pub(crate) bytes: u64,
}

/// A list or an output, as a line names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    /// A list of this many records, by the programs that fill it.
    List(u64, BTreeSet<&'static str>),
    /// The output of this many meshlets (its counter's number).
    Output(u64, u32),
}

impl What {
    fn room(&self) -> u64 {
        match self {
            What::List(room, _) | What::Output(room, _) => *room,
        }
    }
}

/// Copies kept until they are read: far more than a frame line's worth.
const SLOTS: usize = 8192;
/// Bytes of a slot, and what it holds before the GPU wrote it.
pub(crate) const SLOT: u64 = 16;
const UNWRITTEN: u32 = u32::MAX;

#[derive(Default)]
struct Log {
    /// By the address of a list's group count: its records, and who fills it.
    lists: HashMap<u64, (u64, BTreeSet<&'static str>)>,
    /// The slots given out and not read yet, oldest first.
    asked: std::collections::VecDeque<(usize, What)>,
    next: usize,
    /// Programs whose buffers were logged.
    said: BTreeSet<&'static str>,
}

fn with<R>(f: impl FnOnce(&mut Log) -> R) -> R {
    static LOG: Mutex<Option<Log>> = Mutex::new(None);
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    f(log.get_or_insert_with(Log::default))
}

impl Log {
    /// A lister's dispatch with `buffers`: its lists, by their group counts.
    fn fills(&mut self, name: &'static str, buffers: &[Buffer]) {
        for count in buffers.iter().filter(|b| b.at == COUNT_AT) {
            let Some(list) = buffers.iter().find(|b| b.slot == count.slot && b.at == LIST_AT) else { continue };
            let entry = self.lists.entry(count.va).or_default();
            if entry.0 != list.bytes / RECORD {
                *entry = (list.bytes / RECORD, BTreeSet::new());
            }
            entry.1.insert(name);
        }
        // (An address the title no longer uses is not worth keeping.)
        if self.lists.len() > 4096 {
            self.lists.clear();
        }
    }

    /// A slot for a count of `what`.
    fn slot(&mut self, what: What) -> usize {
        let slot = self.next % SLOTS;
        self.next = self.next.wrapping_add(1);
        if self.asked.len() >= SLOTS {
            self.asked.pop_front();
        }
        self.asked.push_back((slot, what));
        slot
    }

    /// The counts there are by now, read with `read`; the others stay for the
    /// next line. By list or output: dispatches, the most asked for, and how
    /// many asked for more than there is room for.
    fn take(&mut self, read: impl Fn(usize) -> u32) -> BTreeMap<What, [u64; 3]> {
        let mut seen: BTreeMap<What, [u64; 3]> = BTreeMap::new();
        for (slot, what) in std::mem::take(&mut self.asked) {
            let n = read(slot);
            if n == UNWRITTEN {
                self.asked.push_back((slot, what));
                continue;
            }
            let room = what.room();
            let s = seen.entry(what).or_default();
            s[0] += 1;
            s[1] = s[1].max(n.into());
            s[2] += u64::from(u64::from(n) > room);
        }
        seen
    }
}

fn line(what: &What, [n, most, over]: [u64; 3]) -> String {
    let who = match what {
        What::List(_, by) => format!("list of {}", by.iter().copied().collect::<Vec<_>>().join(" + ")),
        What::Output(_, counter) => format!("output {counter}"),
    };
    let unit = if matches!(what, What::List(..)) { "records" } else { "meshlets" };
    format!("{NAME}: {who}: at most {most} of {} {unit} in {n} dispatches, {over} past the end", what.room())
}

/// The slots, made at the first copy.
#[cfg(windows)]
fn memory() -> Option<&'static crate::metal::SharedBuffer> {
    static MEMORY: OnceLock<Option<crate::metal::SharedBuffer>> = OnceLock::new();
    MEMORY.get_or_init(|| crate::metal::metal()?.new_buffer(SLOTS * SLOT as usize)).as_ref()
}

#[cfg(windows)]
fn word(memory: &crate::metal::SharedBuffer, slot: usize) -> *mut u32 {
    (memory.cpu + slot * SLOT as usize) as *mut u32
}

/// Where the GPU is to copy a count of `what`: a buffer and an offset.
#[cfg(windows)]
fn place(what: What) -> Option<(crate::metal::Handle, u64)> {
    let memory = memory()?;
    let slot = with(|log| log.slot(what));
    // SAFETY: a word of the buffer, `SLOTS` slots long.
    unsafe { word(memory, slot).write_volatile(UNWRITTEN) };
    Some((memory.handle, slot as u64 * SLOT))
}

/// A lister's dispatch with these writable buffers.
#[cfg(windows)]
pub(crate) fn fills(name: &'static str, buffers: &[Buffer]) {
    let first = with(|log| {
        log.fills(name, buffers);
        log.said.insert(name)
    });
    if first {
        tracing::info!("{NAME}: {name}: writable buffers {buffers:x?}");
    }
}

/// An indirect dispatch whose first record is at `va`: where to copy the
/// group count, if a list's.
#[cfg(windows)]
pub(crate) fn reads_count(va: u64) -> Option<(crate::metal::Handle, u64)> {
    let (room, by) = with(|log| log.lists.get(&va).cloned())?;
    place(What::List(room, by))
}

/// The dispatch that gives the draws their places, with its constants (the
/// counter's number, the first draw, the draws, the room) and its counters'
/// address: the counter's address, and where to copy it.
#[cfg(windows)]
pub(crate) fn gives_places(constants: &[u32], counters: u64) -> Option<(u64, (crate::metal::Handle, u64))> {
    let &[counter, first, draws, room, ..] = constants else { return None };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(counter, first, draws, room, "{NAME}: the places' first dispatch"));
    Some((counters + u64::from(counter) * 4, place(What::Output(room.into(), counter))?))
}

/// The lines, at a frame line.
#[cfg(windows)]
pub(crate) fn log() {
    if !on() {
        return;
    }
    let Some(memory) = memory() else { return };
    // SAFETY: words of the buffer; the GPU writes each whole.
    let seen = with(|log| log.take(|slot| unsafe { word(memory, slot).read_volatile() }));
    for (what, counts) in &seen {
        tracing::info!("{}", line(what, *counts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(slot: u8, at: u32, va: u64, bytes: u64) -> Buffer {
        Buffer { slot, at, va, bytes }
    }

    /// A list is known by its group count's address and said with everyone who
    /// fills it; a list remade with another size there starts again.
    #[test]
    fn a_list_is_known_by_its_group_count() {
        let mut log = Log::default();
        let list = [buffer(1, COUNT_AT, 0x1000, 12), buffer(1, LIST_AT, 0x2000, 640), buffer(2, LIST_AT, 0x3000, 16)];
        log.fills("tree", &list);
        log.fills("prop", &list);
        assert_eq!(log.lists[&0x1000], (40, BTreeSet::from(["prop", "tree"])));
        log.fills("grass", &[list[0], buffer(1, LIST_AT, 0x2000, 1600)]);
        assert_eq!(log.lists[&0x1000], (100, BTreeSet::from(["grass"])));
        // A count with no list in its own table is none.
        log.fills("tree", &[buffer(3, COUNT_AT, 0x9000, 12), buffer(4, LIST_AT, 0x2000, 640)]);
        assert!(!log.lists.contains_key(&0x9000));
    }

    /// Counts the GPU has not written stay for the next line; the others give
    /// the most asked for and how many were past the end.
    #[test]
    fn a_line_has_the_most_asked_for_and_waits_for_the_rest() {
        let mut log = Log::default();
        let output = What::Output(100, 2);
        for _ in 0..4 {
            log.slot(output.clone());
        }
        let values = [90, 101, UNWRITTEN, 100];
        let seen = log.take(|slot| values[slot]);
        assert_eq!(seen[&output], [3, 101, 1]);
        assert_eq!(line(&output, seen[&output]), "VICTORY_CULL_LOG: output 2: at most 101 of 100 meshlets in 3 dispatches, 1 past the end");
        assert_eq!(log.asked.len(), 1);
        let seen = log.take(|_| 7);
        assert_eq!(seen[&output], [1, 7, 0]);
        assert!(log.asked.is_empty());
    }

    #[test]
    fn roles_by_program() {
        assert_eq!(role("55679a0547649d0b"), Some(Role::Lister("tree")));
        assert_eq!(role(PLACES), Some(Role::Places));
        assert_eq!(role("4fb416369fc50b6e"), None);
    }
}
