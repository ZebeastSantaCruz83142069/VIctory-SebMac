//! macOS port, for the lab: where the player is, for the pilot
//! (`VICTORY_PILOT`, victory-hle's gameinput_pilot.rs), and which pools the
//! title keeps, to find the vehicles round them.
//!
//! Reads the title's memory and changes nothing. Offsets are the ones of
//! [`crate::pool_watch`], checked there against the build's bytes.

use std::sync::atomic::AtomicU64;
#[cfg(windows)]
use std::sync::atomic::Ordering;

#[cfg(windows)]
use crate::pool_watch::{FOCUS, POSITION, Reader, known, place_of};

/// Where the image is mapped, once its bytes are known to be the build the
/// offsets are for.
static BASE: AtomicU64 = AtomicU64::new(0);

/// The player's entity as it stands now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Player {
    pub entity: usize,
    /// East, north and up, in metres.
    pub place: [f32; 3],
    /// The three rows before the position: the entity's own directions, if
    /// it is a matrix as the engine's others are.
    pub rows: [[f32; 3]; 3],
}

/// The image at `base` is asked about from now on; false if it is another
/// build.
#[cfg(windows)]
pub fn image_at(base: u64) -> bool {
    let known = known(base);
    if known {
        BASE.store(base, Ordering::Relaxed);
    }
    known
}

/// Three floats of a row of four.
fn row(bytes: &[u8; 0x40], n: usize) -> [f32; 3] {
    std::array::from_fn(|k| f32::from_le_bytes(bytes[n * 16 + k * 4..][..4].try_into().unwrap()))
}

/// The player, or `None` before there is one.
#[cfg(windows)]
pub fn player() -> Option<Player> {
    let base = BASE.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return None;
    }
    let mut reader = Reader::default();
    let entity = reader.pointer(base + FOCUS as usize).filter(|&e| e != 0)?;
    let bytes = reader.bytes::<0x40>(entity + POSITION - 0x30)?;
    let (x, y) = place_of(bytes[0x30..].try_into().unwrap())?;
    Some(Player { entity, place: [x, y, row(&bytes, 3)[2]], rows: std::array::from_fn(|n| row(&bytes, n)) })
}

/// Something of the title's that has a place: its address, its class (where
/// in the image its table of functions lies) and where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thing {
    pub at: usize,
    pub class: u32,
    pub place: [f32; 3],
}

/// Where the image's tables of functions lie (RVAs): its read-only data.
const TABLES: std::ops::Range<u32> = 0x05f4_1000..0x067e_2000;

/// The place in the four words of a position, if it is within `reach` metres
/// of `near`. Most of the memory is told apart by the two halves of the last
/// word alone, the squares of 32 m the place is counted from.
fn within(words: [u32; 4], near: [f32; 3], reach: f32) -> Option<[f32; 3]> {
    let square = |v: u32| (f32::from(v as u16 as i16) * 32.0, f32::from((v >> 16) as u16 as i16) * 32.0);
    let (east, north) = square(words[3]);
    let far = reach + 64.0;
    if (east - near[0]).abs() > far || (north - near[1]).abs() > far {
        return None;
    }
    let at = |n: usize| f32::from_bits(words[n]);
    // A position is counted from its square's corner or middle.
    let sane = at(0).abs() <= 64.0 && at(1).abs() <= 64.0 && at(2).abs() <= 2000.0 && at(2) != 0.0;
    let place = [east + at(0), north + at(1), at(2)];
    (sane && (0..3).map(|k| (place[k] - near[k]).powi(2)).sum::<f32>() <= reach * reach).then_some(place)
}

/// The things within `reach` metres of `near` in the GiB of memory that holds
/// `beside` (the player's own entity): the title keeps its live objects
/// together. A pass over memory; not for every frame.
#[cfg(windows)]
pub fn things(beside: usize, near: [f32; 3], reach: f32) -> Vec<Thing> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    let base = BASE.load(Ordering::Relaxed) as usize;
    let mut found = Vec::new();
    if base == 0 || beside == 0 {
        return found;
    }
    let (from, to) = (beside & !((1 << 30) - 1), (beside | ((1 << 30) - 1)) + 1);
    let mut at = from;
    while at < to {
        // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid; the call reads
        // the address space's bookkeeping, not `at` itself.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
            break;
        }
        let end = (info.BaseAddress as usize + info.RegionSize).min(to);
        if info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE {
            let mut p = at.next_multiple_of(16) + POSITION;
            while p + 16 <= end {
                // SAFETY: committed, readable a moment ago; the title keeps
                // its live objects' memory. Plain data others may change.
                let words = unsafe { (p as *const [u32; 4]).read_volatile() };
                if let Some(place) = within(words, near, reach) {
                    // SAFETY: as above; `p - POSITION` is not before `at`.
                    let table = unsafe { ((p - POSITION) as *const usize).read_volatile() };
                    if let Some(class) = table.checked_sub(base).and_then(|c| u32::try_from(c).ok()).filter(|c| TABLES.contains(c) && c % 8 == 0) {
                        found.push(Thing { at: p - POSITION, class, place });
                    }
                }
                p += 16;
            }
        }
        at = end.max(at + 4096);
    }
    found
}

/// The places now of things by address and class; `None` for one that is gone.
#[cfg(windows)]
pub fn places_now(things: impl Iterator<Item = (usize, u32)>) -> Vec<Option<[f32; 3]>> {
    let base = BASE.load(Ordering::Relaxed) as usize;
    // One reader: the runs of memory it has asked about answer for them all.
    let mut reader = Reader::default();
    let mut place = |(at, class): (usize, u32)| {
        let table = reader.pointer(at)?;
        let bytes = reader.bytes::<16>(at + POSITION)?;
        let (x, y) = place_of(&bytes)?;
        let z = f32::from_le_bytes(bytes[8..12].try_into().unwrap());
        (table == base + class as usize).then_some([x, y, z])
    };
    things.map(&mut place).collect()
}

/// A pool of the title's: where its pointer lies in the image, the size of
/// an entry, how many fit and how many are in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pool {
    pub at: u32,
    pub size: u32,
    pub capacity: u32,
    pub used: u32,
}

/// A pool's header (0x38 bytes), if it can be one.
fn pool_of(at: u32, h: &[u8; 0x38]) -> Option<Pool> {
    let dword = |k: usize| u32::from_le_bytes(h[k..k + 4].try_into().unwrap());
    let pointer = |k: usize| u64::from_le_bytes(h[k..k + 8].try_into().unwrap());
    let (size, capacity, used) = (dword(8), dword(0xc), dword(0x10));
    let fits = (0x40..=0x8000).contains(&size)
        && size.is_multiple_of(8)
        && (4..=1 << 17).contains(&capacity)
        && used <= capacity
        && (1 << 16..1 << 47).contains(&pointer(0))
        && (1 << 16..1 << 47).contains(&pointer(0x28))
        // The bits all set while an entry is in use: a run from the lowest.
        && dword(0x30).count_ones() >= 8
        && dword(0x30).wrapping_add(1).is_power_of_two();
    fits.then_some(Pool { at, size, capacity, used })
}

/// The pools whose pointers lie in the image's data (`from..to`, RVAs).
#[cfg(windows)]
pub fn pools(from: u32, to: u32) -> Vec<Pool> {
    let base = BASE.load(Ordering::Relaxed) as usize;
    let mut found = Vec::new();
    if base == 0 {
        return found;
    }
    let (mut reader, mut headers) = (Reader::default(), Reader::default());
    for at in (from..to).step_by(8) {
        let Some(header) = reader.pointer(base + at as usize).filter(|h| (1 << 16..1 << 47).contains(h) && h % 8 == 0) else {
            continue;
        };
        found.extend(headers.bytes::<0x38>(header).and_then(|h| pool_of(at, &h)));
    }
    found
}

/// The places of the entries in use of the pool whose pointer is at `at`,
/// with their addresses.
#[cfg(windows)]
pub fn places(at: u32) -> Vec<(usize, [f32; 3])> {
    let base = BASE.load(Ordering::Relaxed) as usize;
    let mut found = Vec::new();
    if base != 0 {
        Reader::default().in_use(base + at as usize, |reader, entity| {
            let Some(bytes) = reader.bytes::<16>(entity + POSITION) else { return };
            let z = f32::from_le_bytes(bytes[8..12].try_into().unwrap());
            found.extend(place_of(&bytes).map(|(x, y)| (entity, [x, y, z])));
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(size: u32, capacity: u32, used: u32, mask: u32) -> [u8; 0x38] {
        let mut h = [0; 0x38];
        h[..8].copy_from_slice(&0x1_2345_0000u64.to_le_bytes());
        h[8..12].copy_from_slice(&size.to_le_bytes());
        h[12..16].copy_from_slice(&capacity.to_le_bytes());
        h[16..20].copy_from_slice(&used.to_le_bytes());
        h[0x28..0x30].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        h[0x30..0x34].copy_from_slice(&mask.to_le_bytes());
        h
    }

    #[test]
    fn a_pool_is_told_by_its_header() {
        let pool = Pool { at: 0x10, size: 0x120, capacity: 22_500, used: 10_853 };
        assert_eq!(pool_of(0x10, &header(0x120, 22_500, 10_853, 0x1ffff)), Some(pool));
        assert_eq!(pool_of(0x10, &header(0x120, 100, 101, 0x1ffff)), None, "more in use than fit");
        assert_eq!(pool_of(0x10, &header(0x120, 100, 10, 0x1fffe)), None, "no run of bits from the lowest");
        assert_eq!(pool_of(0x10, &header(0x121, 100, 10, 0x1ffff)), None, "no size of an entry");
        assert_eq!(pool_of(0x10, &[0; 0x38]), None);
    }

    #[test]
    fn a_place_near_by_is_told_from_other_memory() {
        // 2,268.5 m west and 5,699.6 m south: 71 squares west, 179 south.
        let word = |x: i16, y: i16| u32::from(x as u16) | u32::from(y as u16) << 16;
        let of = |x: f32, y: f32, z: f32, w: u32| [x.to_bits(), y.to_bits(), z.to_bits(), w];
        let here = [-2268.5, -5699.6, 1.0];
        let there = of(3.5, 28.4, 1.5, word(-71, -179));
        assert_eq!(within(there, here, 5.0), Some([-2268.5, -5699.6, 1.5]));
        assert_eq!(within(there, [-2268.5, -5599.6, 1.0], 90.0), None, "too far");
        assert_eq!(within(of(3.5, 28.4, 1.5, word(-60, -179)), here, 90.0), None, "another square");
        assert_eq!(within(of(f32::NAN, 28.4, 1.5, word(-71, -179)), here, 90.0), None);
        assert_eq!(within([0; 4], [0.0; 3], 90.0), None, "empty memory at the map's middle");
    }

    #[test]
    fn rows_are_three_floats_of_four() {
        let mut bytes = [0u8; 0x40];
        for (k, v) in [1.0f32, 2.0, 3.0, 9.0].iter().enumerate() {
            bytes[0x10 + 4 * k..][..4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(row(&bytes, 1), [1.0, 2.0, 3.0]);
        assert_eq!(row(&bytes, 0), [0.0; 3]);
    }
}
