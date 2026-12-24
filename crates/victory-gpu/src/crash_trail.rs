//! mac: what touched the title's memory lately, written to a file when the
//! title crashes (`VICTORY_CRASH_TRAIL=1`, off by default).
//!
//! Why: on 22 December 2026 a drive ended when four of the title's threads
//! read pointers out of streamed resources that held something else
//! (smooth 16-bit values). The log had no error, and nothing in it said
//! what had last written or mapped those pages. This keeps that.
//!
//! What is kept, in rings of fixed size (the oldest events go first; about
//! the last minute of a drive): every physical page mapped, unmapped or
//! copied by the GPU's page mappings; every read of DirectStorage, by file
//! and offset, and where it landed; what the GPU's copies, fills and
//! copy-backs wrote; the pages shaders wrote through the page table; and
//! submissions with the last one finished. An event is four words and
//! costs one shared add and four stores: no lock, no allocation (about 35 MiB in all).
//!
//! On a fatal exception ([`fatal`]) the rings, the title's mapped views and
//! the memory the faulting thread's registers lead to go to
//! `crash-trail-<n>.bin` beside `crashes.log`. The last [`FILES`] are kept.
//! Nothing leaves the machine. `tools/macos/crash-trail.py` reads the file.
//!
//! `VICTORY_CRASH_TRAIL_EVERY=<seconds>` writes the rings and the views to
//! `trail-<n>.bin` that often as well, for runs that look for a hazard
//! without waiting for a crash. `VICTORY_CRASH_TRAIL_CHECK=<seconds>`
//! (`victory_hle`'s `page_check`) looks for pages that changed though
//! nothing of the title's writes them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Crashes kept (`crash-trail-0.bin` on, the oldest written over).
const FILES: usize = 3;
/// The first bytes of a file.
const MAGIC: &[u8; 8] = b"VTRAIL1\0";
/// A physical page of the title's.
const PAGE: usize = 1 << 16;

/// What an event tells. `at`, `len`, `extra` and `more` of [`note`] by kind;
/// a "place" is [`place`]'s number of a physical page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Pages mapped at `at`: `more` the first's place.
    Map = 1,
    /// Pages no longer mapped at `at`: `more` the first's place.
    Unmap = 2,
    /// The GPU's page mapping copied to `at` (`more`: from; 0 unmaps),
    /// `extra` the submissions on their way then.
    GpuMapping = 3,
    /// A scattered mapping call: `len` pages, the first at `at`.
    Scatter = 4,
    /// Memory reserved or committed for the title: `more` kind and flags.
    Reserve = 5,
    /// Memory the title gave back.
    Free = 6,
    /// A storage read lands at address `at`: `extra` 0 begins, 1 done, 2
    /// failed; `more` [`source`]'s file and offset.
    ReadTo = 16,
    /// A storage read lands in physical pages from place `at` on.
    ReadToPages = 17,
    /// The GPU copies, fills or clears `at` in the submission `more`.
    GpuWrite = 32,
    /// ... which has run.
    GpuWritten = 33,
    /// Shaders wrote these pages through the page table (seen before the
    /// submission after `more`).
    GpuPages = 34,
    /// A buffer copied back by the processor.
    BackBuffer = 35,
    /// A texture copied back by the processor: `more` its tiled bytes.
    BackTexture = 36,
    /// A value written once a list has run.
    BackValue = 37,
    /// A command's range runs past its mapped memory at submission: `more`
    /// the bytes mapped from `at`.
    Short = 38,
    /// Submission `at` queued: `len` words.
    Submit = 39,
    /// Submissions up to `at` have run.
    Finished = 40,
}

impl Kind {
    fn ring(self) -> usize {
        match self as u8 {
            // Few, and early: beside the mappings they would be written over
            // long before a crash, and the address areas are known by them.
            5 | 6 => 3,
            // About 2,000 a second: beside the others they would halve the
            // time those are kept.
            37 => 4,
            0..16 => 0,
            16..32 => 1,
            _ => 2,
        }
    }
}

/// One event: address, length and `extra`, `more`, then the stamp (its
/// microseconds, thread and kind), written last.
#[repr(C, align(32))]
struct Slot([AtomicU64; 4]);

struct Ring {
    /// Events so far; the slot of event `n` is `n % slots`.
    next: AtomicU64,
    /// Power of two.
    size: usize,
    slots: OnceLock<Box<[Slot]>>,
}

impl Ring {
    const fn new(size: usize) -> Self {
        assert!(size.is_power_of_two());
        Self { next: AtomicU64::new(0), size, slots: OnceLock::new() }
    }

    fn slots(&self) -> &[Slot] {
        self.slots.get_or_init(|| (0..self.size).map(|_| Slot([const { AtomicU64::new(0) }; 4])).collect())
    }

    fn put(&self, words: [u64; 4]) {
        let slot = &self.slots()[self.next.fetch_add(1, Relaxed) as usize & (self.size - 1)];
        // A reader that meets a slot half written sees no stamp.
        slot.0[3].store(0, Relaxed);
        for (to, word) in slot.0.iter().zip(words) {
            to.store(word, Relaxed);
        }
    }

    /// The events there are, oldest first.
    fn read(&self) -> Vec<[u64; 4]> {
        let next = self.next.load(Relaxed);
        let have = next.min(self.size as u64);
        let slots = self.slots();
        (next - have..next)
            .map(|n| std::array::from_fn(|k| slots[n as usize & (self.size - 1)].0[k].load(Relaxed)))
            .filter(|words: &[u64; 4]| words[3] != 0)
            .collect()
    }
}

/// Mappings; storage reads; what the GPU and copy-backs wrote; address
/// areas; values written back. On the drive of 22 December about 7,000
/// mapping events a second at the crash.
static RINGS: [Ring; 5] =
    [Ring::new(1 << 19), Ring::new(1 << 18), Ring::new(1 << 18), Ring::new(1 << 13), Ring::new(1 << 16)];
/// Set while a file is written: the rings stay as they were at the crash.
static HELD: AtomicBool = AtomicBool::new(false);

/// Whether `VICTORY_CRASH_TRAIL=1` (read once).
#[inline]
pub fn on() -> bool {
    /// 0 not read yet, 1 off, 2 on.
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Relaxed) {
        0 => {
            let on = crate::switch::on("VICTORY_CRASH_TRAIL");
            STATE.store(1 + u8::from(on), Relaxed);
            on
        }
        state => state == 2,
    }
}

fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

const LEN_BITS: u32 = 40;

/// Keeps an event ([`Kind`]); one load without the switch. `len` counts up
/// to 2^40, `extra` up to 2^24.
#[inline]
pub fn note(kind: Kind, at: u64, len: u64, extra: u32, more: u64) {
    if on() {
        put(kind, at, len, extra, more);
    }
}

fn put(kind: Kind, at: u64, len: u64, extra: u32, more: u64) {
    if HELD.load(Relaxed) {
        return;
    }
    let len = len.min((1 << LEN_BITS) - 1) | u64::from(extra.min((1 << 24) - 1)) << LEN_BITS;
    RINGS[kind.ring()].put([at, len, more, stamp(kind)]);
}

/// Microseconds since the start (40 bits), the thread (16) and the kind (8).
fn stamp(kind: Kind) -> u64 {
    let micros = started().elapsed().as_micros() as u64 & ((1 << 40) - 1);
    micros << 24 | u64::from(thread() as u16) << 8 | kind as u64
}

#[cfg(windows)]
fn thread() -> u32 {
    // SAFETY: no arguments. Thread numbers are multiples of 4.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() / 4 }
}

#[cfg(not(windows))]
fn thread() -> u32 {
    0
}

/// The number of physical page `index` of the section at `section` (its
/// address in this process): the section's turn from 1 on, then the page.
pub fn place(section: usize, index: usize) -> u64 {
    static SECTIONS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
    let section = section as u64;
    for (n, slot) in SECTIONS.iter().enumerate() {
        let seen = match slot.compare_exchange(0, section, Relaxed, Relaxed) {
            Ok(_) => section,
            Err(seen) => seen,
        };
        if seen == section {
            return (n as u64 + 1) << 32 | index as u64;
        }
    }
    33 << 32 | index as u64
}

/// The files storage reads named, in the order they first came.
static NAMES: Mutex<(Vec<String>, Option<HashMap<String, u16>>)> = Mutex::new((Vec::new(), None));

/// `path`'s number (16 bits) and the offset read there (48 bits). Call it
/// only with [`on`].
pub fn source(path: &str, offset: u64) -> u64 {
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let (list, by_name) = &mut *names;
    let by_name = by_name.get_or_insert_with(HashMap::new);
    let n = match by_name.get(path) {
        Some(&n) => n,
        None => {
            let n = u16::try_from(list.len()).unwrap_or(u16::MAX);
            if n != u16::MAX {
                list.push(path.to_owned());
                by_name.insert(path.to_owned(), n);
            }
            n
        }
    };
    u64::from(n) << 48 | offset & ((1 << 48) - 1)
}

/// A title view: its address, its length and the place of its first page.
pub type View = (usize, usize, u64);

/// Gives the title's mapped views now, or none if their lock is held.
static VIEWS: OnceLock<fn() -> Option<Vec<View>>> = OnceLock::new();

/// A fatal exception, as the crash handler saw it.
pub struct Fatal<'a> {
    /// What the crash log says of it.
    pub text: &'a str,
    /// The registers that may hold addresses, by name.
    pub registers: &'a [(&'static str, u64)],
    /// The folder of the crash log.
    pub folder: &'a Path,
}

/// Starts the recorder if it is on: `views` gives the title's mapped views,
/// `folder` is where periodic files go.
pub fn start(views: fn() -> Option<Vec<View>>, folder: PathBuf) {
    if !on() {
        return;
    }
    let _ = VIEWS.set(views);
    let _ = started();
    let bytes: usize = RINGS.iter().map(|r| r.slots().len() * size_of::<Slot>()).sum();
    tracing::info!(
        "VICTORY_CRASH_TRAIL=1: the last {} mappings, {} storage reads and {} GPU writes are kept ({} MiB), and written to \
         crash-trail-<n>.bin beside crashes.log if the title crashes; the file stays on this machine",
        RINGS[0].size,
        RINGS[1].size,
        RINGS[2].size,
        bytes >> 20
    );
    let every = std::env::var("VICTORY_CRASH_TRAIL_EVERY").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&s| s > 0);
    let Some(every) = every else { return };
    let spawned = std::thread::Builder::new().name("victory trail".into()).spawn(move || {
        for n in 0.. {
            std::thread::sleep(Duration::from_secs(every));
            let file = folder.join(format!("trail-{n}.bin"));
            let views = VIEWS.get().and_then(|views| views());
            if let Err(error) = write_file(&file, "", &[], views.as_deref(), true) {
                tracing::warn!(%error, "the trail could not be written: no more of them");
                return;
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "no thread for the periodic trail");
    }
}

/// Writes what is kept to `file` now, `text` before it: for a check that
/// found something wrong while the title still runs.
pub fn write_now(file: &Path, text: &str) -> std::io::Result<()> {
    let views = VIEWS.get().and_then(|views| views());
    write_file(file, text, &[], views.as_deref(), true)
}

/// Writes what is kept, and the memory the registers lead to, for a fatal
/// exception. Threads that fault together write one after another: the
/// first with the rings, one within the next seconds without them (they say
/// the same). Returns the file.
pub fn fatal(crash: &Fatal) -> Option<PathBuf> {
    if !on() {
        return None;
    }
    /// Files written by this process, and when the last with rings was.
    static WRITTEN: Mutex<(usize, Option<Instant>)> = Mutex::new((0, None));
    /// The most a process writes: a title that lives on after its faults
    /// does not fill the disk.
    const MOST: usize = 8;
    HELD.store(true, Relaxed);
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if written.0 >= MOST {
        HELD.store(false, Relaxed);
        return None;
    }
    let rings = written.1.is_none_or(|at| at.elapsed() > Duration::from_secs(5));
    // The crash's file, then what threads beside it leave: `-1`, `-2`...
    static FILE: OnceLock<usize> = OnceLock::new();
    let n = *FILE.get_or_init(|| next_file(crash.folder));
    let file = match written.0 {
        0 => crash.folder.join(format!("crash-trail-{n}.bin")),
        k => crash.folder.join(format!("crash-trail-{n}-{k}.bin")),
    };
    let views = views_within(Duration::from_millis(300));
    let done = write_file(&file, crash.text, crash.registers, views.as_deref(), rings);
    written.0 += 1;
    if rings && done.is_ok() {
        written.1 = Some(Instant::now());
    }
    drop(written);
    HELD.store(false, Relaxed);
    done.ok().map(|()| file)
}

/// The views, asked for again for `most` while their lock is held.
fn views_within(most: Duration) -> Option<Vec<View>> {
    let ask = VIEWS.get()?;
    let started = Instant::now();
    loop {
        if let Some(views) = ask() {
            return Some(views);
        }
        if started.elapsed() > most {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The number of the next crash's file in `folder`: a free one, else the
/// oldest crash's, whose files are removed.
fn next_file(folder: &Path) -> usize {
    let age = |n: usize| std::fs::metadata(folder.join(format!("crash-trail-{n}.bin"))).and_then(|m| m.modified()).ok();
    let n = (0..FILES).find(|&n| age(n).is_none()).unwrap_or_else(|| (0..FILES).min_by_key(|&n| age(n)).unwrap_or(0));
    for k in 1..32 {
        let _ = std::fs::remove_file(folder.join(format!("crash-trail-{n}-{k}.bin")));
    }
    n
}

/// A file of chunks, each a four-letter name, four bytes of 0, its length
/// and its bytes.
struct Chunks {
    file: std::io::BufWriter<std::fs::File>,
}

impl Chunks {
    fn put(&mut self, name: &[u8; 4], parts: &[&[u8]]) -> std::io::Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.file.write_all(name)?;
        self.file.write_all(&[0; 4])?;
        self.file.write_all(&(len as u64).to_le_bytes())?;
        parts.iter().try_for_each(|p| self.file.write_all(p))
    }
}

fn bytes_of(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn write_file(
    file: &Path,
    text: &str,
    registers: &[(&'static str, u64)],
    views: Option<&[View]>,
    rings: bool,
) -> std::io::Result<()> {
    let mut out = Chunks { file: std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(file)?) };
    out.file.write_all(MAGIC)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let mut head = format!("unix_ms={}\nmicros={}\n", now.as_millis(), started().elapsed().as_micros());
    for (name, value) in registers {
        head.push_str(&format!("{name}={value:#x}\n"));
    }
    head.push_str(text);
    out.put(b"HEAD", &[head.as_bytes()])?;
    if rings {
        for (n, ring) in RINGS.iter().enumerate() {
            let events = ring.read();
            let words: Vec<u8> = events.iter().flat_map(|e| bytes_of(e)).collect();
            out.put(&[b'R', b'I', b'N', b'0' + n as u8], &[&words])?;
        }
        let names = NAMES.lock().map(|n| n.0.join("\n")).unwrap_or_default();
        out.put(b"NAME", &[names.as_bytes()])?;
    }
    if let Some(views) = views {
        let words: Vec<u8> = views.iter().flat_map(|&(at, len, place)| bytes_of(&[at as u64, len as u64, place])).collect();
        out.put(b"VIEW", &[&words])?;
    }
    // What was reached goes to the file first: the memory is read last, as
    // the one part that asks for something of a process that is failing.
    out.file.flush()?;
    for (at, bytes) in reached(registers, Instant::now() + LONGEST, read) {
        out.put(b"MEMO", &[&(at as u64).to_le_bytes(), &bytes])?;
    }
    out.file.flush()?;
    out.file.get_mut().seek(SeekFrom::End(0)).map(drop)
}

/// Bytes read at an address a register or a pointer names.
const BLOCK: usize = 1 << 10;
/// Blocks kept, whole pages kept, and blocks looked through in all.
const BLOCKS: usize = 2048;
const PAGES: usize = 96;
const LOOKED: usize = 1 << 17;
/// How long the looking may take.
const LONGEST: Duration = Duration::from_secs(2);

/// Whether `value` may be an address of the title's.
fn is_address(value: u64) -> bool {
    (0x1_0000..0x7fff_ffff_0000).contains(&value)
}

/// The memory `registers` lead to: the whole pages the registers name, the
/// blocks the pointers there name, and those there; then the whole page
/// around each place that holds a value of a register that is no address at
/// all (what the title took for a pointer): the page that holds the wrong
/// thing. `read` gives bytes, or none where nothing can be read.
fn reached(
    registers: &[(&'static str, u64)],
    until: Instant,
    read: impl Fn(usize, usize) -> Option<Vec<u8>>,
) -> Vec<(usize, Vec<u8>)> {
    let mut out: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut pages: HashSet<usize> = HashSet::new();
    let whole = |at: usize, pages: &mut HashSet<usize>, out: &mut Vec<(usize, Vec<u8>)>| {
        let page = at & !(PAGE - 1);
        if pages.len() < PAGES && pages.insert(page) {
            // A page not mapped whole gives what of it is, by 4 KiB.
            match read(page, PAGE) {
                Some(bytes) => out.push((page, bytes)),
                None => out.extend((page..page + PAGE).step_by(4096).filter_map(|at| Some((at, read(at, 4096)?)))),
            }
        }
    };
    let wild: HashSet<u64> = registers.iter().map(|r| r.1).filter(|&v| !matches!(v >> 48, 0 | 0xffff)).collect();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut next: VecDeque<(usize, u32)> = VecDeque::new();
    for &(_, value) in registers {
        if is_address(value) {
            whole(value as usize, &mut pages, &mut out);
            next.push_back((value as usize, 0));
        }
    }
    let (mut holders, mut kept) = (Vec::new(), 0);
    while let Some((at, depth)) = next.pop_front() {
        if seen.len() >= LOOKED || Instant::now() > until {
            break;
        }
        let at = at & !7;
        if !seen.insert(at / 64) {
            continue;
        }
        // To the end of its 4 KiB page if the next one cannot be read.
        let len = if depth < 2 { BLOCK } else { BLOCK / 2 };
        let Some(bytes) = read(at, len).or_else(|| read(at, (4096 - at % 4096).min(len))) else { continue };
        for (k, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
            let value = u64::from_le_bytes(*word);
            if wild.contains(&value) {
                holders.push(at + k * 8);
            }
            if depth < 2 && is_address(value) && value.is_multiple_of(4) {
                next.push_back((value as usize, depth + 1));
            }
        }
        if depth > 0 && kept < BLOCKS {
            kept += 1;
            out.push((at, bytes));
        }
    }
    // The page that holds the wrong thing is kept whatever the others took.
    pages.clear();
    for at in holders {
        whole(at, &mut pages, &mut out);
    }
    out
}

#[cfg(windows)]
fn read(at: usize, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; len];
    crate::host::read_into(at as *const u8, &mut bytes).then_some(bytes)
}

#[cfg(not(windows))]
fn read(_: usize, _: usize) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_keeps_the_latest_events_in_order() {
        let ring = Ring::new(8);
        assert!(ring.read().is_empty());
        for n in 1..=5 {
            ring.put([n, 0, 0, n]);
        }
        assert_eq!(ring.read().iter().map(|e| e[0]).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        for n in 6..=20 {
            ring.put([n, 0, 0, n]);
        }
        assert_eq!(ring.read().iter().map(|e| e[0]).collect::<Vec<_>>(), [13, 14, 15, 16, 17, 18, 19, 20]);
        // One half written has no stamp yet and is left out.
        ring.slots()[2].0[3].store(0, Relaxed);
        assert_eq!(ring.read().len(), 7);
    }

    #[test]
    fn places_and_sources_pack_apart() {
        let (a, b) = (place(0x1000, 7), place(0x2000, 7));
        assert_ne!(a, b);
        assert_eq!((a & 0xffff_ffff, place(0x1000, 9) - a), (7, 2));
        let (one, two) = (source("one.rpf", 0x1234), source("two.rpf", 0x1234));
        assert_ne!(one >> 48, two >> 48);
        assert_eq!((one & 0xffff_ffff_ffff, source("one.rpf", 0x99) >> 48), (0x1234, one >> 48));
    }

    /// The memory a chain of pointers leads to is read, and the page that
    /// holds the wrong thing is read whole, as in the crash it was made for:
    /// `[r14+0x100]`, `[+0x1a8]`, `[+0x18]`.
    #[test]
    fn the_page_a_wild_pointer_came_from_is_read_whole() {
        const WILD: u64 = 0xbb3a_b9a4_b808_b682;
        let mut memory: HashMap<usize, Vec<u8>> = HashMap::new();
        let mut set = |at: usize, value: u64| {
            let page = memory.entry(at & !(PAGE - 1)).or_insert_with(|| vec![0; PAGE]);
            page[at % PAGE..at % PAGE + 8].copy_from_slice(&value.to_le_bytes());
        };
        set(0x1652_9f0c0 + 0x100, 0x17d0_b0690);
        set(0x17d0_b0690 + 0x1a8, 0x2d6c_e9000);
        set(0x2d6c_e9000 + 0x18, WILD);
        let read = |at: usize, len: usize| -> Option<Vec<u8>> {
            let mut out = Vec::new();
            for at in at..at + len {
                out.push(memory.get(&(at & !(PAGE - 1)))?[at % PAGE]);
            }
            Some(out)
        };
        let registers = [("rax", WILD), ("r14", 0x1652_9f0c0), ("rcx", 3), ("rdx", 0x5000_0000)];
        let got = reached(&registers, Instant::now() + Duration::from_secs(60), read);
        assert!(got.iter().any(|(at, bytes)| (*at, bytes.len()) == (0x1652_90000, PAGE)), "the register's page");
        let page = got.iter().find(|(at, bytes)| (*at, bytes.len()) == (0x2d6c_e0000, PAGE)).expect("the wrong page");
        assert_eq!(page.1[0x9018..0x9020], WILD.to_le_bytes());
        assert!(got.iter().any(|(at, _)| *at == 0x17d0_b0690), "the object between them");
    }

    #[test]
    fn a_file_holds_its_chunks() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("trail.bin");
        write_file(&file, "text", &[("rax", 0x10)], Some(&[(0x1_0000, PAGE, 5)]), true).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(&bytes[..8], MAGIC);
        let (mut at, mut names) = (8, Vec::new());
        while at < bytes.len() {
            let len = u64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize;
            names.push(String::from_utf8(bytes[at..at + 4].to_vec()).unwrap());
            if names.last().unwrap() == "HEAD" {
                assert!(String::from_utf8_lossy(&bytes[at + 16..at + 16 + len]).contains("rax=0x10\ntext"));
            }
            at += 16 + len;
        }
        assert_eq!(at, bytes.len());
        assert_eq!(names, ["HEAD", "RIN0", "RIN1", "RIN2", "RIN3", "RIN4", "NAME", "VIEW"]);
    }

    #[test]
    fn crash_files_take_turns() {
        let folder = tempfile::tempdir().unwrap();
        for want in 0..FILES {
            assert_eq!(next_file(folder.path()), want);
            std::fs::write(folder.path().join(format!("crash-trail-{want}.bin")), "x").unwrap();
            std::fs::write(folder.path().join(format!("crash-trail-{want}-1.bin")), "x").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(next_file(folder.path()), 0, "the oldest");
        assert!(!folder.path().join("crash-trail-0-1.bin").exists());
        assert!(folder.path().join("crash-trail-1-1.bin").exists());
    }
}
