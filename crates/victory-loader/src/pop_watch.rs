//! macOS port: when the title asks for the models it has yet to show
//! (`VICTORY_POP_WATCH=1`, off by default; log only).
//!
//! Trees appear seconds late and metres away while the reads they need take
//! milliseconds. This says which step the time goes to. Each frame the
//! title's scene streamer goes over the entities that are visible and have
//! no model, scores them, and fills a table with the streaming objects it
//! wants for them; an object leaves the table when its entity stops being a
//! candidate (its model is there, it is out of view, or others score more).
//! A thread reads that table every 10 ms, copies only, and follows each
//! object through the frames:
//!
//! - `asked`: how long the objects that left the table had been in it. Long
//!   means the title asked in time and loading, a dependency or the creation
//!   took it; the ones over a second get a line of their own, with the state
//!   of their streaming record.
//! - trees appearing late with short times here were asked for late, or were
//!   never without a model (a level of detail that switched late).
//! - `no model`: the visible entities without one, the most in a frame.
//! - `speed` and `in a vehicle` as the title's own streaming rules read them.
//! - `textures`: the texture streamer's lists of level changes that wait, and
//!   the most its pending job held (the title stops a job at 512 changes,
//!   1,024 blocks or 128 first loads).
//!
//! Where these are was read out of the title's code for this port (build
//! 1.0.2.1); only offsets and a few bytes that tell the build are here
//! (docs/asset-policy.md). Memory is read with `ReadProcessMemory`, which
//! fails where a table has moved instead of faulting.

use std::collections::HashMap;

/// The switch.
pub const WATCH_SWITCH: &str = "VICTORY_POP_WATCH";

/// Bytes that tell the build: three loads of the globals below.
#[cfg(windows)]
const SIGNATURES: [(usize, &[u8]); 4] = [
    (0x266_a055, &[0x8b, 0x05, 0xd9, 0xbf, 0x8a, 0x07]),
    (0x266_a061, &[0x48, 0x8b, 0x0d, 0xd0, 0xbf, 0x8a, 0x07]),
    (0x4d9_eda0, &[0x48, 0x8b, 0x05, 0x99, 0xc4, 0x8a, 0x02, 0xc3]),
    (0x3bd_e1ab, &[0x48, 0x89, 0x05, 0x9e, 0x9d, 0x6c, 0x05]),
];

/// The table of wanted objects: cells (a power of two), objects in it, and
/// the pointer to the cells, 8 bytes each: the object's number in the low 28
/// bits (all set: empty) and its score.
const TABLE: usize = 0x9f1_6030;
const EMPTY: u32 = 0x0fff_ffff;
/// The scene streamer's frame number.
const FRAME: usize = 0x9f3_6100;
/// Visible entities with no model, counted up in a frame and zeroed.
const NO_MODEL: usize = 0x9f1_60c4;
/// Entities handed on to be made, of the frame.
const TO_MAKE: usize = 0x9f3_60f8;
/// The focus's speed (a float) and a byte that is 1 in a road vehicle.
const SPEED: usize = 0x98d_7810;
const IN_VEHICLE: usize = 0x98d_781d;
/// The texture streamer's four lists (u16 head, u16 tail), its node pool (16
/// bytes a node, 1-based, the next at +2) and its pending job.
const TEX_LISTS: usize = 0x98d_26a8;
const TEX_NODES: usize = 0x98c_c2d0;
const TEX_PENDING: usize = 0x9c3_d808;

/// An object in the table.
#[derive(Clone, Copy)]
struct Wanted {
    since_ms: u64,
    since_frame: u32,
    score: f32,
}

/// What was seen since the last line.
#[derive(Default)]
struct Pops {
    wanted: HashMap<u32, Wanted>,
    /// The table's frame looked at last.
    frame: Option<u32>,
    frames: u32,
    new: u32,
    /// (ms, frames) of the objects that left.
    left: Vec<(u64, u32)>,
    no_model: u32,
    to_make: u32,
    most_wanted: usize,
    speed: f32,
    in_vehicle: bool,
    /// The most entries that waited in the texture lists, and the most the
    /// pending job held: level changes, blocks, first loads.
    textures: u32,
    job: [u32; 3],
}

/// An object that was wanted this long gets a line when it goes.
const LATE_MS: u64 = 1000;

impl Pops {
    /// The table of frame `frame` at `now`; the objects that left it after
    /// [`LATE_MS`] or more are given back.
    fn look(&mut self, frame: u32, now: u64, table: &[(u32, f32)]) -> Vec<(u32, u64, u32, f32)> {
        if self.frame == Some(frame) {
            return Vec::new();
        }
        self.frame = Some(frame);
        self.frames += 1;
        self.most_wanted = self.most_wanted.max(table.len());
        let there: HashMap<u32, f32> = table.iter().copied().collect();
        let mut late = Vec::new();
        let left = &mut self.left;
        self.wanted.retain(|&id, w| {
            if there.contains_key(&id) {
                return true;
            }
            let (ms, frames) = (now - w.since_ms, frame.wrapping_sub(w.since_frame));
            left.push((ms, frames));
            if ms >= LATE_MS {
                late.push((id, ms, frames, w.score));
            }
            false
        });
        for (&id, &score) in &there {
            let new = &mut self.new;
            let w = self.wanted.entry(id).or_insert_with(|| {
                *new += 1;
                Wanted { since_ms: now, since_frame: frame, score }
            });
            w.score = w.score.max(score);
        }
        late
    }

    /// The line; what it counts starts over.
    fn line(&mut self, now: u64) -> String {
        let mut ms: Vec<u64> = self.left.iter().map(|l| l.0).collect();
        let mut frames: Vec<u64> = self.left.iter().map(|l| u64::from(l.1)).collect();
        let waiting = self.wanted.values().filter(|w| now - w.since_ms >= LATE_MS).count();
        let oldest = self.wanted.values().map(|w| now - w.since_ms).max().unwrap_or(0);
        let line = format!(
            "pop watch: {} frames, speed {:.1}{}; no model: most {} in a frame, {} handed on; asked: most {} at once, new {}, left {} \
             after ms {} frames {}; still asked {}, over 1 s {waiting}, the oldest {:.1} s; textures waiting: most {}; job most {}/{}/{}",
            self.frames,
            self.speed,
            if self.in_vehicle { " in a vehicle" } else { "" },
            self.no_model,
            self.to_make,
            self.most_wanted,
            self.new,
            self.left.len(),
            spread(&mut ms),
            spread(&mut frames),
            self.wanted.len(),
            oldest as f64 / 1e3,
            self.textures,
            self.job[0],
            self.job[1],
            self.job[2],
        );
        *self = Pops { wanted: std::mem::take(&mut self.wanted), frame: self.frame, ..Pops::default() };
        line
    }
}

/// "p50/p95/max".
fn spread(v: &mut [u64]) -> String {
    v.sort_unstable();
    let Some(&max) = v.last() else { return "-".into() };
    let at = |p: usize| v[(v.len() - 1) * p / 100];
    format!("{}/{}/{max}", at(50), at(95))
}

/// The objects in the table's cells.
fn cells(bytes: &[u8]) -> Vec<(u32, f32)> {
    bytes
        .chunks_exact(8)
        .filter_map(|c| {
            let key = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) & EMPTY;
            (key != EMPTY).then(|| (key, f32::from_le_bytes([c[4], c[5], c[6], c[7]])))
        })
        .collect()
}

/// `len` bytes at `at`, or none where they cannot all be read.
#[cfg(windows)]
fn read(at: usize, len: usize) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    let (mut out, mut got) = (vec![0u8; len], 0usize);
    // SAFETY: a copy into `out`; the call checks the source.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), len, &mut got) };
    (at != 0 && ok != 0 && got == len).then_some(out)
}

#[cfg(windows)]
fn dword(at: usize) -> Option<u32> {
    read(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[cfg(windows)]
fn pointer(at: usize) -> Option<usize> {
    read(at, 8).map(|b| usize::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

/// The table as it is between two equal looks at its frame, count and place
/// (it may still have been filled in between: such a look is one of many).
#[cfg(windows)]
fn table(base: usize) -> Option<(u32, Vec<(u32, f32)>)> {
    let head = || Some((dword(base + FRAME)?, read(base + TABLE, 16)?));
    let (frame, h) = head()?;
    let capacity = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
    let at = usize::from_le_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
    if !capacity.is_power_of_two() || capacity > 1 << 17 {
        return None;
    }
    let cells = cells(&read(at, capacity * 8)?);
    (head()? == (frame, h)).then_some((frame, cells))
}

/// The entries waiting in the texture streamer's lists (each list followed
/// for at most 2,048).
#[cfg(windows)]
fn textures(base: usize) -> Option<u32> {
    let (lists, nodes) = (read(base + TEX_LISTS, 16)?, pointer(base + TEX_NODES)?);
    let mut n = 0;
    for list in 0..4 {
        let mut index = u16::from_le_bytes([lists[4 * list], lists[4 * list + 1]]);
        for _ in 0..2048 {
            if index == 0 {
                break;
            }
            let node = read(nodes + 16 * (usize::from(index) - 1), 8)?;
            if (u32::from_le_bytes([node[4], node[5], node[6], node[7]]) >> 29) as usize != list {
                break;
            }
            n += 1;
            index = u16::from_le_bytes([node[2], node[3]]);
        }
    }
    Some(n)
}

/// Starts the thread for the title mapped at `base`. Says why if it does not.
#[cfg(windows)]
pub fn watch(base: u64) -> Result<(), &'static str> {
    use std::time::{Duration, Instant};
    let base = base as usize;
    if SIGNATURES.iter().any(|&(rva, bytes)| read(base + rva, bytes.len()).as_deref() != Some(bytes)) {
        return Err("not the build it was written for (bytes differ)");
    }
    std::thread::Builder::new()
        .name("victory pop watch".into())
        .spawn(move || {
            let started = Instant::now();
            let (mut pops, mut said, mut said_late) = (Pops::default(), Instant::now(), 0u32);
            let mut turn = 0u32;
            loop {
                std::thread::sleep(Duration::from_millis(10));
                turn = turn.wrapping_add(1);
                let now = started.elapsed().as_millis() as u64;
                if let Some((frame, table)) = table(base) {
                    for (object, ms, frames, score) in pops.look(frame, now, &table) {
                        said_late += 1;
                        if said_late <= 12 {
                            tracing::info!("pop watch late: object {object:#x} left the asked ones after {ms} ms, {frames} frames, score {score:.2}");
                        }
                    }
                }
                pops.no_model = pops.no_model.max(dword(base + NO_MODEL).unwrap_or(0));
                pops.to_make = pops.to_make.max(dword(base + TO_MAKE).unwrap_or(0));
                if let Some(job) = pointer(base + TEX_PENDING).filter(|&j| j != 0).and_then(|j| read(j + 0x70, 0x24)) {
                    for (most, at) in pops.job.iter_mut().zip([0, 4, 0x20]) {
                        *most = (*most).max(u32::from_le_bytes([job[at], job[at + 1], job[at + 2], job[at + 3]]));
                    }
                }
                if turn.is_multiple_of(10) {
                    pops.textures = pops.textures.max(textures(base).unwrap_or(0));
                }
                if said.elapsed() >= Duration::from_secs(2) {
                    said = Instant::now();
                    pops.speed = dword(base + SPEED).map_or(0.0, f32::from_bits);
                    pops.in_vehicle = read(base + IN_VEHICLE, 1).is_some_and(|b| b[0] == 1);
                    tracing::info!("{}{}", pops.line(now), if said_late > 12 { format!("; late lines left out {}", said_late - 12) } else { String::new() });
                    said_late = 0;
                }
            }
        })
        .map(|_| ())
        .map_err(|_| "its thread did not start")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cells_of_a_table_are_its_objects() {
        let mut bytes = Vec::new();
        for (key, score) in [(0x5000_0123u32, 4.5f32), (0xffff_ffff, 0.0), (0x0fff_ffff, 1.0), (0x77, 9.0)] {
            bytes.extend(key.to_le_bytes());
            bytes.extend(score.to_le_bytes());
        }
        assert_eq!(cells(&bytes), [(0x123, 4.5), (0x77, 9.0)], "the top four bits left out, the empty ones too");
    }

    #[test]
    fn an_object_is_timed_from_the_frame_that_asks_to_the_one_that_does_not() {
        let mut p = Pops::default();
        assert!(p.look(10, 0, &[(1, 2.0), (2, 1.0)]).is_empty());
        assert!(p.look(10, 5, &[]).is_empty(), "the same frame's table is looked at once");
        assert!(p.look(11, 60, &[(1, 3.0), (2, 1.0), (3, 1.0)]).is_empty());
        assert!(p.look(12, 120, &[(1, 1.0), (3, 1.0)]).is_empty(), "2 left after 120 ms");
        assert_eq!(p.look(40, 2_000, &[(3, 1.0)]), [(1, 2_000, 30, 3.0)], "1 was late, with its highest score");
        let line = p.line(2_000);
        assert!(
            line.contains("4 frames") && line.contains("asked: most 3 at once, new 3, left 2 after ms 120/120/2000 frames 2/2/30"),
            "{line}"
        );
        assert!(line.contains("still asked 1, over 1 s 1, the oldest 1.9 s"), "{line}");
        // Counts start over; what is asked for stays, with its time.
        assert_eq!(p.look(41, 2_060, &[]), [(3, 2_000, 30, 1.0)]);
        assert!(p.line(2_100).contains("1 frames") && p.line(2_100).contains("left 0 after ms - frames -"));
    }
}
