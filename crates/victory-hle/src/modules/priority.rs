//! `VICTORY_THREAD_PRIORITY` (off by default): a probe of thread priorities
//! on the frame's path under Wine on macOS.
//!
//! Wine's server turns a Windows priority into a Mach one
//! (`server/thread.c`, `get_mach_importance`: base 31 plus
//! `-31 + (p - 1) * 63 / 14`, with `p` the class base 8 plus the thread's
//! own): below normal 27, normal 31, above normal 36, highest 40, time
//! critical 63 (fixed, not timeshare). The title runs its command-list and
//! memory threads below normal (27): under its recording workers and under
//! our own threads, all at normal (31).
//!
//! - `title`: a thread the title sets below normal runs above normal
//!   (27 -> 36); `GetThreadPriority` still answers below normal for it.
//!   mac: with `VICTORY_METAL_AB=title` (series 6; the idea of the fork of
//!   the same base, ~/larp-ref-1219 79a3a467, `LARP_OPT_RECORD_PRIORITY`'s
//!   `ab`; GPL-3.0-or-later, no code of theirs) only in every other 64
//!   frames, turned as `idle`'s are below; a lift the macbox port kept on
//!   ended in a lower frame rate (N-253), so it is measured by halves.
//! - `title_ds`: that, and the DirectStorage workers run above normal too
//!   (31 -> 36), level with those threads, so the lift takes no core from
//!   streaming.
//! - mac: `ds`: the DirectStorage workers alone run above normal (31 -> 36);
//!   the title's threads stay where it set them. Above the title's recording
//!   threads (27) and our own (31, rayon's among them), which under
//!   `VICTORY_MIRROR_PUT_OFF=1` make slots instead of sleeping on BUILDING
//!   (series pb, 12 Dec: streaming p95 64.7 -> 124.4 ms with the worker's own
//!   time unchanged).
//!
//! - mac: `log`: nothing is changed. Every priority the title sets is said,
//!   and every 5 s a line: the threads it set below normal, and which
//!   threads ordered reads, at what priority and with how much processor
//!   time (each measures its own as it orders, through the Metal bridge:
//!   under Wine the time of another thread reads as 0 and one's own as the
//!   whole process's, so that of one that orders none is not known). (It sets
//!   some to -15, next to nothing on macOS: whether those order its reads is
//!   the question.) With the time each says its priority as macOS has it,
//!   the base one and the one it runs at ("mac 27/27"): what Wine's server
//!   made of the Windows one is then read, not taken from the formula above.
//!
//! - mac: `idle` (series 5; report_lada_directions2.md, section 1): a thread
//!   the title sets to -15 (idle: 0 on macOS, the last to get a core) runs
//!   at -2 (lowest: 22 on macOS, still under the title's recording threads
//!   at 27 and ours at 31); `GetThreadPriority` still answers -15 for it.
//!   The title sets six threads so, and one of them orders half of all its
//!   reads. With it everything `log` says is said. With
//!   `VICTORY_METAL_AB=idle` those threads are at -2 only in every other 64
//!   frames (a thread of ours turns them when the halves turn), and the
//!   line has each thread's orders, submits and processor time by half.
//!
//! - mac: `record` (Timur's specification of 21 December, N-529): a thread
//!   of the title's at normal that starts a command list's recording runs
//!   above normal from then on (31 -> 36 on macOS); `GetThreadPriority`
//!   still answers normal for it. In a profile of 20 December the title's
//!   13 threads at normal were its recording workers, ready for 155 ms a
//!   frame and on a core for 97. A thread at another priority is left as
//!   it is (the main recording thread is above normal already), and once
//!   the title sets such a thread's priority itself it has what the title
//!   asks. With `VICTORY_METAL_AB=record` only in every other 64 frames.
//!   Every 5 s a line: the threads lifted, each with its priority as macOS
//!   has it. Our own threads at normal (streaming's workers, the XMA
//!   decoder, rayon's) are then under those threads.
//!
//! - mac: `record_frame`, `record_feed`, `record_all` (Lada's report of 21
//!   December on what `record` cost in session 8a): `record`, and with it
//!   those it pushed down. `record_frame` (her V1): the title's frame thread
//!   (the one that presents), which the title sets above normal and which
//!   then shares 36 with the lifted recording threads and waits for a core
//!   in its heap sync, runs highest (+2, 40 on macOS) and reads back above
//!   normal. `record_feed` (V2): our DirectStorage workers and XMA decoder
//!   run above normal (31 -> 36), level with the recording threads, and the
//!   title's thread that orders reads, set idle (-15, 0 on macOS: the last
//!   to get a core), runs at normal (31) and reads back idle.
//!   `record_feed_pool` and `record_all_pool` (session 9: with `record_all`
//!   the heap sync took 3.2 ms a frame more, its slots being synced by
//!   rayon's global pool at normal, under the lifted threads): as
//!   `record_feed` and `record_all`, and the threads of rayon's global pool
//!   run above normal too (36), level with the recording threads. They are
//!   in the 5 s line as "rayon N", their macOS priority read again at each
//!   line. Not with `VICTORY_METAL_HIGH_PRIORITY=2`, which sets the pool
//!   highest by itself (the later of the two wins). `record_all`
//!   (V3): both. Each is lifted once, on its own thread (the frame thread at
//!   a present, the orderer at a read it orders, ours as they start), and
//!   only from what the title asked of it: a frame thread at anything but
//!   above normal, or an orderer at anything but idle, is left and said.
//!   What the title asks later is what the thread has. A thread lifted from
//!   the title's ask is listed with a handle of ours, open while it is, so
//!   that its number is not given to another thread meanwhile (N-340). The
//!   5 s line names every thread lifted, its part and its priority as macOS
//!   has it. By halves (`VICTORY_METAL_AB=record`) only the recording
//!   threads turn.
//!
//! - mac: `record_high` (22 December): `record_all_pool`, but the title's
//!   recording threads run highest (+2, 40 on macOS), one step above our
//!   workers and the pool, which stay at 36; the title still reads normal
//!   for them. By halves (`VICTORY_METAL_AB=record`) half A is
//!   `record_all_pool` itself (the recording threads at 36) and half B this:
//!   the 5 s line then says, for each recording thread and by half, its
//!   priority as macOS had it when the thread last read it in that half, how
//!   often it read it and how many of the reads were not that half's level
//!   (some are expected at the turns: the thread that turns them looks every
//!   20 ms). Without the halves they are at 40 the whole run. The main
//!   recording thread (about 100 lists a frame, against some 24 of each
//!   worker) the title sets above normal itself, so it stays at 36, under
//!   the workers in half B; the thread that presents it sets time critical
//!   (the run x2 of 22 December), and that one is left. `record_high_main`:
//!   and the main one (any recording thread the title set above normal) goes
//!   with the workers: 36 in half A, 40 in half B, reading back above normal.
//!
//! - mac: `record_fixed` (from ZverDVD M1 Max v0.5.0: 736a0b03, f2e1bb6e):
//!   `record_high`, and the title's recording threads have macOS's priority
//!   41 and are not timeshared. At 40 and timeshared, as Wine's server sets
//!   highest, macOS lowers a thread for the time it runs: upstream saw them
//!   at 32 to 39 in 39 to 46 % of its looks, level with or under the title's
//!   own pool (40, timeshared, never above it). And our DirectStorage
//!   workers run highest too (40, not 36), so that a read is not what waits
//!   for a core. Set through the thread's Mach port by the Metal bridge
//!   (`victory_gpu::MetalThreadPort`), on top of highest, which is what
//!   Windows has for it and the title reads back as normal. Wine's server
//!   puts it back at every `SetThreadPriority` of the thread, so each
//!   recording thread looks every 64 lists and is set again where it is not
//!   at its level; the 5 s line counts those. By halves
//!   (`VICTORY_METAL_AB=record`) half A is 40, timeshared, and half B 41;
//!   the thread that turns them does it through the ports alone. A thread
//!   the title sets itself has what it asked. Without the bridge it is
//!   `record_high`, and that is said. `record_fixed_alone`: the workers stay
//!   at 36.
//!
//! With record_high, an idle thread can be the first reader. Until it
//! orders a read, macOS priority zero can keep it from reaching the code
//! that promotes it. Give those candidates LOWEST during startup only.
//! A reader still gets NORMAL and a later title request takes precedence.
//!
//! `VICTORY_STARTUP_FLOOR=world` (off by default): that startup floor holds
//! for every thread the title sets to idle until its world is drawn, not
//! until the first read is ordered, a menu is drawn or 30 s have passed.
//! Idle is macOS priority 0, which macOS runs on the efficiency cores alone,
//! after everything else there. On an M1 Max with its two efficiency cores
//! full of background work a thread at 0 got no time at all: a piece of work
//! handed to it began 5.1, 5.2 and 11.2 s later, when that load ended. At
//! 22 it began within 0.1 ms, as without the load
//! (`tools/macos/tests/idle-floor.sh`). The two black starts of 25 December
//! were made 1.9 and 4.0 minutes after a restart, while Spotlight indexed.
//! The title makes two idle threads as it starts. The one that orders reads
//! was lifted; the other was back at 0 from the first order on, seconds
//! before a menu. `=always` never ends the floor, in play too (not measured).
//!
//! Nothing here runs streaming below where it was: a slower stream shows as
//! models and buildings loading late, a loss of quality.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

/// What [`VICTORY_THREAD_PRIORITY`](self) changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mode {
    /// The title's below-normal threads run above normal.
    pub title: bool,
    /// The DirectStorage workers run above normal.
    pub streaming: bool,
    /// Only said, nothing changed.
    pub log: bool,
    /// The title's idle threads (-15) run at lowest (-2).
    pub idle: bool,
    /// The title's threads at normal that record command lists run above normal.
    pub record: bool,
    /// With `record`: the title's frame thread runs highest.
    pub frame: bool,
    /// With `record`: our streaming workers and XMA decoder run above
    /// normal, and the title's idle thread that orders reads at normal.
    pub feed: bool,
    /// With `feed`: rayon's global pool (the heap sync's slots, texture
    /// detiling) runs above normal too.
    pub pool: bool,
    /// With `record`: the recording threads run highest, not above normal.
    pub high: bool,
    /// With `high`: and so does a recording thread the title set above
    /// normal itself (the main one).
    pub main: bool,
    /// With `high`: and so do our DirectStorage workers.
    pub reads: bool,
    /// With `high`: the recording threads have macOS's 41, not timeshared,
    /// not 40.
    pub fixed: bool,
}

pub(crate) const BELOW_NORMAL: i32 = -1;
pub(crate) const ABOVE_NORMAL: i32 = 1;
pub(crate) const NORMAL: i32 = 0;
/// `THREAD_PRIORITY_HIGHEST`.
pub(crate) const HIGHEST: i32 = 2;
/// `THREAD_PRIORITY_IDLE` and `THREAD_PRIORITY_LOWEST`.
pub(crate) const IDLE: i32 = -15;
pub(crate) const LOWEST: i32 = -2;

const fn mode_of(title: bool, streaming: bool) -> Mode {
    Mode { title, streaming, log: false, idle: false, record: false, frame: false, feed: false, pool: false, high: false, main: false, reads: false, fixed: false }
}

/// The switch's value: `title`, `title_ds`, `ds`, `log`, `idle`, `record`,
/// `record_frame`, `record_feed`, `record_all`, the last two with `_pool`,
/// `record_high`, `record_high_main`, `record_fixed` or `record_fixed_alone`; anything else is off.
pub(crate) fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("title") => mode_of(true, false),
        Some("title_ds") => mode_of(true, true),
        Some("ds") => mode_of(false, true),
        Some("log") => Mode { log: true, ..Mode::default() },
        // (What `log` says is said with it: its line is how it is read.)
        Some("idle") => Mode { log: true, idle: true, ..Mode::default() },
        Some("record") => Mode { record: true, ..Mode::default() },
        Some("record_frame") => Mode { record: true, frame: true, ..Mode::default() },
        Some("record_feed") => Mode { record: true, feed: true, ..Mode::default() },
        Some("record_all") => Mode { record: true, frame: true, feed: true, ..Mode::default() },
        Some("record_feed_pool") => Mode { record: true, feed: true, pool: true, ..Mode::default() },
        Some("record_all_pool") => Mode { record: true, frame: true, feed: true, pool: true, ..Mode::default() },
        Some("record_high") => Mode { record: true, frame: true, feed: true, pool: true, high: true, ..Mode::default() },
        Some("record_high_main") => Mode { main: true, ..parse(Some("record_high")) },
        Some("record_fixed") => Mode { reads: true, ..parse(Some("record_fixed_alone")) },
        Some("record_fixed_alone") => Mode { fixed: true, ..parse(Some("record_high")) },
        _ => Mode::default(),
    }
}

/// The priority a recording thread of the title's runs at under `record` and
/// its kin (`lifted`: in half B, or always without halves). In half A it has
/// what it has in the run it is measured against: normal, and with
/// `record_high` above normal (`record_all_pool`). With `record_fixed`
/// highest in both: what differs is macOS's own ([`record_mac`]).
#[cfg_attr(not(windows), allow(dead_code))]
fn record_level(mode: Mode, lifted: bool) -> i32 {
    match (mode.high, lifted) {
        _ if mode.fixed => HIGHEST,
        (true, true) => HIGHEST,
        (true, false) | (false, true) => ABOVE_NORMAL,
        (false, false) => NORMAL,
    }
}

/// Wine's steps for the three recording priorities, relative to this
/// process's normal. A background task can start at 26 instead of 31.
#[cfg_attr(not(windows), allow(dead_code))]
fn mac_base(normal: u32, priority: i32) -> u32 {
    normal + match priority {
        HIGHEST => 9,
        ABOVE_NORMAL => 5,
        _ => 0,
    }
}

/// The base priority macOS is to have for a recording thread
/// ([`record_level`]; `lifted` as there): with `record_fixed` 41 in half B
/// and 40, `record_high`'s, in half A (in a process whose normal is 31).
#[cfg_attr(not(windows), allow(dead_code))]
fn record_mac(mode: Mode, normal: u32, lifted: bool) -> u32 {
    mac_base(normal, record_level(mode, lifted)) + u32::from(mode.fixed && lifted)
}

/// The initial read precedes the lift. The main recording thread can
/// already be above normal when it is first observed.
#[cfg_attr(not(windows), allow(dead_code))]
fn normal_from(asked: i32, before: Option<[u32; 2]>) -> u32 {
    before.and_then(|m| m[0].checked_sub(mac_base(0, asked))).unwrap_or(31)
}

/// What a recording thread read of its own priority in one half since the
/// last line: as macOS has it (base, current) at the last read, the reads
/// that gave one, and those of them whose base was not that half's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Levels {
    mac: Option<[u32; 2]>,
    reads: u32,
    other: u32,
}

impl Levels {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn read(&mut self, mac: Option<[u32; 2]>, base: u32) {
        let Some(now) = mac else { return };
        self.mac = mac;
        self.reads += 1;
        self.other += u32::from(now[0] != base);
    }
}

/// The line's words on the recording threads' priorities by half
/// (`record_high` with `VICTORY_METAL_AB=record`).
#[cfg_attr(not(windows), allow(dead_code))]
fn level_words(mode: Mode, normal: u32, mut threads: Vec<(u32, [Levels; 2])>) -> String {
    threads.sort_unstable_by_key(|t| t.0);
    let one = |l: &Levels| match l.mac {
        Some([base, current]) => format!("mac {base}/{current} (reads {}, not at the half's level {})", l.reads, l.other),
        None => "not read".to_owned(),
    };
    let each: Vec<String> = threads.iter().map(|(id, [a, b])| format!("{id} A {} B {}", one(a), one(b))).collect();
    format!(
        "; recording threads by half (A {}, B {}): {}",
        record_mac(mode, normal, false),
        record_mac(mode, normal, true),
        each.join(", ")
    )
}

/// The switch's value as the 5 s line names it (`record` and its kin).
#[cfg_attr(not(windows), allow(dead_code))]
fn value_name(mode: Mode) -> &'static str {
    match (mode.frame, mode.feed, mode.pool) {
        _ if mode.fixed && mode.reads => "record_fixed",
        _ if mode.fixed => "record_fixed_alone",
        _ if mode.main => "record_high_main",
        _ if mode.high => "record_high",
        (true, true, true) => "record_all_pool",
        (false, true, true) => "record_feed_pool",
        (true, true, false) => "record_all",
        (true, false, _) => "record_frame",
        (false, true, false) => "record_feed",
        (false, false, _) => "record",
    }
}

/// `VICTORY_STARTUP_FLOOR`: how long the title's idle threads keep their
/// startup priority under `record_high`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Floor {
    /// Until one of them orders the first read.
    #[default]
    Order,
    /// Until the world is drawn, whatever they order.
    World,
    Always,
}

fn parse_floor(value: Option<&str>) -> Floor {
    match value.map(str::trim) {
        Some("world") => Floor::World,
        Some("always") => Floor::Always,
        _ => Floor::Order,
    }
}

/// The switch, read once.
#[cfg_attr(not(windows), allow(dead_code))]
fn floor() -> Floor {
    static FLOOR: OnceLock<Floor> = OnceLock::new();
    *FLOOR.get_or_init(|| parse_floor(std::env::var("VICTORY_STARTUP_FLOOR").ok().as_deref()))
}

/// A frame with this many draws or more shows a start screen (boot frames
/// draw up to 3, `gameinput_menu`).
pub(super) const SCREEN_DRAWS: u64 = 6;

/// A frame with this many draws or more shows the world: it has 500 to
/// thousands, loading pictures and start screens 13 at most.
const WORLD_DRAWS: u64 = 200;

/// Why the startup window is over, if it is: `elapsed` since the title first
/// set a priority, `draws` in the last presented frame. `World` has no limit
/// in time: a start still without its world is one that needs the floor.
#[cfg_attr(not(windows), allow(dead_code))]
fn startup_over(floor: Floor, elapsed: std::time::Duration, draws: u64) -> Option<&'static str> {
    match floor {
        Floor::Order if draws >= SCREEN_DRAWS => Some("menu drawn"),
        Floor::Order => (elapsed.as_secs() >= 30).then_some("time"),
        Floor::World => (draws >= WORLD_DRAWS).then_some("world drawn"),
        Floor::Always => None,
    }
}

/// The switch, read once.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let mode = parse(std::env::var("VICTORY_THREAD_PRIORITY").ok().as_deref());
        if mode != Mode::default() {
            tracing::info!(
                title = mode.title,
                streaming = mode.streaming,
                log = mode.log,
                idle = mode.idle,
                record = mode.record,
                frame = mode.frame,
                feed = mode.feed,
                pool = mode.pool,
                high = mode.high,
                main = mode.main,
                reads = mode.reads,
                fixed = mode.fixed,
                halves = halves_of(mode).is_some(),
                "VICTORY_THREAD_PRIORITY: title = the title's below-normal threads at above normal; \
                 streaming = dstorage workers at above normal; idle = the title's idle threads (-15) at lowest (-2); \
                 record = the title's threads at normal that record command lists at above normal; \
                 frame = the title's frame thread at highest; feed = our streaming workers and XMA decoder at above normal, \
                 the title's idle thread that orders reads at normal; pool = rayon's global pool at above normal; \
                 high = the recording threads at highest, not above normal (by halves: above normal in half A, highest in half B); \
                 main = with them the recording thread the title set above normal itself; \
                 reads = with them our streaming workers; \
                 fixed = the recording threads at macOS's 41, not timeshared, not at 40 (by halves: 40 in half A, 41 in half B)"
            );
        }
        #[cfg(windows)]
        if mode.record {
            victory_gpu::on_title_recording(host::recording);
        }
        #[cfg(windows)]
        if mode.frame {
            victory_gpu::on_title_present(host::presenting);
        }
        mode
    });
    // The pool is lifted outside the reading above (a review's note): the broadcast waits for every thread
    // of the pool, and a thread that asks the mode meanwhile does not wait on it (it finds the flag set and goes on).
    #[cfg(windows)]
    if mode.pool {
        static LIFTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        // (A load first: the flag is written once, not at every asking of the mode.)
        if !LIFTED.load(std::sync::atomic::Ordering::Relaxed) && !LIFTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
            host::raise_pool();
        }
    }
    mode
}

/// Whose lift `ab` (`VICTORY_METAL_AB`) asks for by halves with `mode`: the
/// priority the title asks that is lifted in half B alone (`idle`: -15,
/// `title`: below normal; `record`: normal, which is what its threads have
/// and no ask of the title's is lifted from); none, every lift is always.
fn halves_named(mode: Mode, ab: Option<&str>) -> Option<i32> {
    match ab.map(str::trim) {
        Some("idle") if mode.idle => Some(IDLE),
        Some("title") if mode.title => Some(BELOW_NORMAL),
        Some("record") if mode.record => Some(NORMAL),
        _ => None,
    }
}

/// [`halves_named`] with the run's `VICTORY_METAL_AB`.
fn halves_of(mode: Mode) -> Option<i32> {
    halves_named(mode, std::env::var("VICTORY_METAL_AB").ok().as_deref())
}

/// [`halves_of`] the switch, read once.
#[cfg_attr(not(windows), allow(dead_code))]
fn halves() -> Option<i32> {
    static HALVES: OnceLock<Option<i32>> = OnceLock::new();
    *HALVES.get_or_init(|| {
        let ab = std::env::var("VICTORY_METAL_AB").ok();
        match ab.as_deref().map(str::trim) {
            Some("idle") if !mode().idle => tracing::warn!("VICTORY_METAL_AB=idle does nothing: its switch (VICTORY_THREAD_PRIORITY=idle) is off"),
            Some("title") if !mode().title => {
                tracing::warn!("VICTORY_METAL_AB=title does nothing: its switch (VICTORY_THREAD_PRIORITY=title or title_ds) is off")
            }
            Some("record") if !mode().record => tracing::warn!("VICTORY_METAL_AB=record does nothing: its switch (VICTORY_THREAD_PRIORITY=record) is off"),
            _ => {}
        }
        halves_of(mode())
    })
}

/// The priority a thread is given when the title asks for `asked` (the
/// idle threads lifted).
#[cfg(test)]
pub(crate) fn given(mode: Mode, asked: i32) -> i32 {
    given_in(mode, asked, true)
}

/// [`given`]; `lifted`: whether the threads are lifted now (in half B, by
/// halves: `VICTORY_METAL_AB=idle` or `=title`; always without them).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn given_in(mode: Mode, asked: i32, lifted: bool) -> i32 {
    if mode.title && asked == BELOW_NORMAL && lifted {
        ABOVE_NORMAL
    } else if mode.idle && asked == IDLE && lifted {
        LOWEST
    } else {
        asked
    }
}

/// What the title reads back for a thread that has `now` and that we gave
/// another priority than the `asked` one: what it asked for, while the
/// thread has what we gave it for that.
#[cfg_attr(not(windows), allow(dead_code))]
fn read_back(now: i32, asked: Option<i32>) -> i32 {
    match asked {
        Some(BELOW_NORMAL) if now == ABOVE_NORMAL => BELOW_NORMAL,
        Some(IDLE) if now == LOWEST => IDLE,
        // (`record`: a thread listed with normal is one lifted from it.)
        // (`record_high`: or to highest.)
        Some(NORMAL) if now == ABOVE_NORMAL || now == HIGHEST => NORMAL,
        // (`record_frame`: the frame thread lifted from above normal; `record_feed`: the orderer from idle.)
        Some(ABOVE_NORMAL) if now == HIGHEST => ABOVE_NORMAL,
        Some(IDLE) if now == NORMAL => IDLE,
        _ => now,
    }
}

/// A thread's orders, submits, processor time (100 ns) and the time (ns)
/// that was measured over, in half A and in half B.
type Halves = [[u64; 4]; 2];

/// The line's words on a thread's halves (`VICTORY_METAL_AB=idle`; `log`'s line).
#[cfg_attr(not(windows), allow(dead_code))]
fn half_words(halves: &Halves) -> String {
    let one = |name: &str, [orders, submits, processor, over]: [u64; 4]| {
        let percent = if over == 0 { "time not known".to_owned() } else { format!("{:.1}%", processor as f64 / 1e5 / (over as f64 / 1e9)) };
        format!("half {name}: orders {orders} submits {submits} {percent}")
    };
    format!(" [{}; {}]", one("A", halves[0]), one("B", halves[1]))
}

/// Whether the title's priorities pass through us.
pub(crate) fn bound() -> bool {
    mode().title || mode().log || mode().record
}

/// Under `log`: the calling thread ordered a read, or (`submit`) sent what
/// it ordered. Under `record_feed` and `record_all`: an orderer the title
/// set idle runs at normal from its first order on.
pub(crate) fn ordered(submit: bool) {
    let mode = mode();
    if mode.log {
        host::ordered(submit);
    }
    if mode.feed && !submit {
        host::ordering();
    }
}

/// The 5 s line's words on a thread: its number, the priority it was given
/// and has now, its priority as macOS has it (base/current) if it said it,
/// the percent of one processor it got if it is known, its orders and
/// submits.
#[cfg_attr(not(windows), allow(dead_code))]
fn words(
    thread: u32,
    asked: Option<i32>,
    now: i32,
    mac: Option<[u32; 2]>,
    percent: Option<f64>,
    [orders, submits]: [u64; 2],
) -> String {
    let asked = asked.map_or("-".to_owned(), |a| a.to_string());
    let mac = mac.map_or(String::new(), |[base, current]| format!(", mac {base}/{current}"));
    let percent = percent.map_or("time not known".to_owned(), |p| format!("{p:.1}%"));
    format!("{thread} (asked {asked}, has {now}{mac}) {percent} orders {orders} submits {submits}")
}

/// `SetThreadPriority` for the title; bound only under `title` and `log`.
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    host::set_priority(mode(), thread, priority)
}

/// `GetThreadPriority` for the title: what it asked for; bound only under
/// `title` and `log`.
pub extern "system" fn GetThreadPriority(thread: *mut c_void) -> i32 {
    host::get_priority(thread)
}

/// A DirectStorage worker starting: raised under `title_ds` and `ds`, and
/// under `record_feed` and `record_all` (and said in their line).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn dstorage_worker() {
    let mode = mode();
    if mode.streaming {
        host::raise_current();
    } else if mode.feed {
        host::raise_ours("dstorage", if mode.reads { HIGHEST } else { ABOVE_NORMAL });
    }
}

/// A thread of ours raised under `record_feed` at work (a read done, a
/// decoder round): every 64th time it reads its priority as macOS has it
/// again, for the line (Lada's P.2). One load without the switch.
pub(crate) fn feed_tick() {
    if mode().feed {
        host::note_ours();
    }
}

/// A thread of ours that feeds the title starting (`part` names it for the
/// line): raised under `record_feed` and `record_all`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn feed_thread(part: &'static str) {
    if mode().feed {
        host::raise_ours(part, ABOVE_NORMAL);
    }
}

#[cfg(windows)]
mod host {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, GetThreadId, GetThreadPriority as get, OpenThread,
        SetThreadPriority as set, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION, WaitForSingleObject,
    };

    /// `SYNCHRONIZE`: the right to wait for a thread's end.
    const SYNCHRONIZE: u32 = 0x0010_0000;

    use super::{
        ABOVE_NORMAL, Floor, HIGHEST, Halves, IDLE, LOWEST, Levels, Mode, NORMAL, floor, given_in, half_words, halves, level_words, mac_base, mode, read_back,
        record_level, record_mac, normal_from, startup_over, value_name,
    };

    /// What a thread is listed for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Part {
        /// The title asked, and was given otherwise (`title`, `idle`).
        Asked,
        /// An idle thread that could issue the first storage read.
        Startup,
        /// `record`: lifted from normal for its recording.
        Record,
        /// `record_high_main`: a recording thread the title set above
        /// normal, lifted from there.
        Main,
        /// `record_frame`: the frame thread, lifted from above normal.
        Frame,
        /// `record_feed`: the orderer of reads, lifted from idle.
        Orderer,
    }

    /// A thread given (or, by halves, at times given) another priority than
    /// the title asked.
    struct Lifted {
        id: u32,
        /// What the title asked.
        asked: i32,
        /// By halves (`VICTORY_METAL_AB=idle` or `=title`): a handle of ours to the
        /// thread, open while it is listed; 0: none. The halves' thread sets
        /// the priority through it, never by the thread's number: while a
        /// handle is open the number is not given to another thread, so a
        /// thread that ended is never mistaken for one made after it
        /// (Timur's review of 18 December).
        handle: usize,
        /// What it is listed for: an ask of the title's, or a lift of
        /// `record`'s family from what the title asked (`asked`). The latter
        /// always hold a handle (N-340).
        part: Part,
        /// Its priority as macOS has it (base, current) as it last read it
        /// itself (`record`'s family).
        mac: Option<[u32; 2]>,
        /// The Mach priority of normal, calibrated before a recording lift.
        normal: u32,
        /// By halves, a recording thread's reads of it in half A and in B
        /// since the last line (`record_high`).
        by_half: [Levels; 2],
        /// `record_fixed`: a recording thread's Mach port, and whether 41 not
        /// timeshared was the last it was given through it (else 40,
        /// timeshared). Changed under the list's lock alone.
        port: Option<(victory_gpu::MetalThreadPort, bool)>,
    }

    /// `record_fixed`: recording threads found at another priority than they
    /// were given and set again, since the last line; and those macOS refused.
    static SET_AGAIN: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

    impl Lifted {
        /// What the thread has in half B (`half_b`) or A.
        fn given(&self, half_b: bool) -> i32 {
            match self.part {
                Part::Asked => given_in(mode(), self.asked, half_b),
                Part::Startup => LOWEST,
                // (Only the recording threads turn with the halves.)
                Part::Record | Part::Main => record_level(mode(), half_b || halves() != Some(NORMAL)),
                Part::Frame => HIGHEST,
                Part::Orderer => NORMAL,
            }
        }

        /// `record_fixed`: gives the thread its level in half B (`half_b`; or
        /// always without the halves) or A through its port; its priority
        /// then as macOS has it.
        fn fix(&mut self, half_b: bool) -> Option<[u32; 2]> {
            let (port, fixed) = self.port.as_mut()?;
            *fixed = half_b || halves() != Some(NORMAL);
            let mac = port.set(*fixed);
            if mac.is_none() {
                SET_AGAIN[1].fetch_add(1, Ordering::Relaxed);
            }
            mac
        }
    }

    /// A handle of ours to thread `id` (0 if refused), for a thread listed
    /// for a lift of `record`'s family: while it is open the thread's number
    /// is not given to another (N-340), and the halves' thread sets the
    /// priority through it.
    fn handle_of(id: u32) -> usize {
        // SAFETY: a live thread's number (caller or title-owned handle); null if refused.
        (unsafe { OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id) }) as usize
    }

    /// Steps at every ask of the title's: a thread of `record`'s family looks
    /// at what the title asked of it again when it has stepped since it last
    /// looked (`presenting`, `ordering`).
    static ASKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// By thread, the count of asks at the title's last ask of it (`lift_from_ask`
    /// sets a thread outside the list's lock and keeps its lift only if the
    /// title asked nothing of that thread meanwhile).
    /// With it, what the title's ask gave the thread (Lada's P.4: what a lift
    /// undone goes back to).
    fn ask_of() -> std::sync::MutexGuard<'static, HashMap<u32, (u64, i32)>> {
        static ASK_OF: std::sync::OnceLock<Mutex<HashMap<u32, (u64, i32)>>> = std::sync::OnceLock::new();
        ASK_OF.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Our own threads lifted (`record_feed`): what they are, their number,
    /// their priority as macOS has it as read when lifted.
    static OURS: Mutex<Vec<(&'static str, u32, Option<[u32; 2]>)>> = Mutex::new(Vec::new());

    /// Threads of `record_frame` and `record_feed` left as they were (the
    /// title had not asked what they are lifted from): their part, number
    /// and what the title asked. The first 16.
    static LEFT: Mutex<Vec<(Part, u32, i32)>> = Mutex::new(Vec::new());

    fn left(part: Part, id: u32, asked: i32) {
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        if left.len() < 16 && !left.iter().any(|l| (l.0, l.1, l.2) == (part, id, asked)) {
            left.push((part, id, asked));
            tracing::info!(thread = id, ?part, asked, "VICTORY_THREAD_PRIORITY: a thread is left as the title set it (it is not at what it would be lifted from)");
        }
    }

    impl Drop for Lifted {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: a handle of ours, closed once.
                unsafe { CloseHandle(self.handle as *mut c_void) };
            }
        }
    }

    /// The threads lifted (few: a list).
    static LIFTED: Mutex<Vec<Lifted>> = Mutex::new(Vec::new());

    fn lifted() -> std::sync::MutexGuard<'static, Vec<Lifted>> {
        LIFTED.lock().unwrap_or_else(|e| e.into_inner())
    }

    // One title per process. All changes are serialized by LIFTED.
    static BOOT_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static BOOT_AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

    /// Called with LIFTED held (`list`).
    fn startup_candidate(list: &mut Vec<Lifted>, mode: Mode, asked: i32, id: u32) -> Option<Lifted> {
        if !mode.high || !mode.feed || BOOT_DONE.load(Ordering::Relaxed) {
            return None;
        }
        let at = BOOT_AT.get_or_init(Instant::now);
        if let Some(why) = startup_over(floor(), at.elapsed(), victory_gpu::queue::last_presented().1) {
            finish_startup(list, why);
            return None;
        }
        if asked != IDLE || id == 0 {
            return None;
        }
        let handle = handle_of(id);
        // If we cannot retain the exact thread to restore it, leave it alone.
        (handle != 0).then_some(Lifted {
            id, asked, handle, part: Part::Startup, mac: None, normal: 31, by_half: Default::default(), port: None,
        })
    }

    /// Called with LIFTED held. A new SetThreadPriority removes the
    /// corresponding entry, so it cannot be undone by this cleanup.
    fn finish_startup(list: &mut Vec<Lifted>, why: &'static str) {
        let mut threads = 0;
        list.retain(|t| {
            if t.part != Part::Startup {
                return true;
            }
            let thread = t.handle as *mut c_void;
            // SAFETY: the entry owns an open handle with set/query/synchronize rights.
            // Do not change a priority set independently outside the title hooks.
            let priority = unsafe {
                if WaitForSingleObject(thread, 0) == WAIT_OBJECT_0 {
                    return false;
                }
                match get(thread) {
                    i32::MAX => return true, // THREAD_PRIORITY_ERROR_RETURN
                    LOWEST if set(thread, IDLE) == 0 => return true, // retry on next tick
                    LOWEST => IDLE,
                    other => other,
                }
            };
            let n = ASKS.fetch_add(1, Ordering::Relaxed) + 1;
            ask_of().insert(t.id, (n, priority));
            threads += 1;
            false
        });
        if !BOOT_DONE.swap(true, Ordering::Relaxed) || threads > 0 {
            tracing::info!(why, threads, "VICTORY_THREAD_PRIORITY: the startup floor ended");
        }
    }

    /// The five-second look at whether the startup window is over: `draws`
    /// in the last presented frame. Also retries a thread that could not be
    /// set back when it ended.
    pub(super) fn startup_tick(draws: u64) {
        let Some(at) = BOOT_AT.get() else { return };
        let over = startup_over(floor(), at.elapsed(), draws);
        let mut list = lifted();
        if BOOT_DONE.load(Ordering::Relaxed) {
            if list.iter().any(|t| t.part == Part::Startup) {
                finish_startup(&mut list, "tried again");
            }
        } else if let Some(why) = over {
            finish_startup(&mut list, why);
        }
    }

    /// Upgrade a provisional entry in place. An ordinary listed lift
    /// cannot be promoted twice, and restoring this reader to IDLE even
    /// briefly could stall the very first request all over again.
    fn promote_startup_reader(id: u32) -> Option<bool> {
        let mut list = lifted();
        let t = list.iter_mut().find(|t| t.id == id && t.part == Part::Startup)?;
        let thread = t.handle as *mut c_void;
        // SAFETY: the caller owns this thread and the entry holds its handle.
        if unsafe { get(thread) != LOWEST || set(thread, NORMAL) == 0 } {
            return Some(false);
        }
        t.part = Part::Orderer;
        let n = ASKS.fetch_add(1, Ordering::Relaxed) + 1;
        ask_of().insert(id, (n, NORMAL));
        if floor() == Floor::Order {
            finish_startup(&mut list, "first order");
        }
        Some(true)
    }

    /// Whether a thread the title asks `asked` for is lifted now: in half B
    /// where the halves are of that ask's lift (`VICTORY_METAL_AB=idle` or
    /// `=title`), always otherwise.
    fn lifted_now(asked: i32) -> bool {
        halves() != Some(asked) || victory_gpu::ab_half_b()
    }

    /// By halves: a thread of ours that gives the threads it turns what
    /// [`given_in`] gives them when half B begins (idle ones -2, below-normal
    /// ones +1) and what the title asked when half A does. It looks every
    /// 20 ms (a half is 64 frames, seconds). Started at the first such
    /// thread.
    fn turn_with_the_halves() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let turn = || {
                // `record_high`: over the threads it turns, so that the turn does not wait for a core behind them
                // (it runs some microseconds every 20 ms).
                // SAFETY: a plain call on our own thread.
                if mode().high && unsafe { set(GetCurrentThread(), HIGHEST) } == 0 {
                    tracing::warn!("VICTORY_THREAD_PRIORITY=record_high: the thread that turns the halves was not raised; the turns may be late");
                }
                // `record_fixed`: level with them in half B, or its turn to half A would wait behind them. (Its port is kept: it does not end.)
                let own = if mode().fixed { victory_gpu::metal_thread_port() } else { None };
                if mode().fixed && own.as_ref().and_then(|port| port.set(true)).is_none() {
                    tracing::warn!("VICTORY_THREAD_PRIORITY=record_fixed: the thread that turns the halves is not at 41; the turns may be late");
                }
                let mut was = victory_gpu::ab_half_b();
                if mode().fixed {
                    // (A recording thread listed before this thread looked may have the other half's.)
                    turn_listed(was);
                }
                loop {
                    std::thread::sleep(Duration::from_millis(20));
                    let now = victory_gpu::ab_half_b();
                    if now != was {
                        was = now;
                        turn_listed(now);
                    }
                }
            };
            if std::thread::Builder::new().name("victory idle halves".into()).spawn(turn).is_err() {
                tracing::warn!("VICTORY_METAL_AB (idle, title): its thread did not start; the threads stay as first set");
            }
        });
    }

    /// The halves' turn to half B (`half_b`) or A: the threads listed with a
    /// handle of ours (the halves' own, `set_priority`) get what they are
    /// given in that half; one that ended goes. Under the list's lock, as
    /// the title's own asks are: a thread it has just set otherwise is in
    /// the list no more.
    pub(super) fn turn_listed(half_b: bool) {
        let mut list = lifted();
        // A thread that ended goes (its handle is closed with it).
        // SAFETY: handles of ours, open while listed; a wait of no time.
        list.retain(|t| {
            let gone = t.handle != 0 && unsafe { WaitForSingleObject(t.handle as *mut c_void, 0) } == WAIT_OBJECT_0;
            if gone {
                // (Said, so that its halves are not counted on after it.)
                tracing::info!(thread = t.id, asked = t.asked, "VICTORY_METAL_AB (idle, title): a thread of the halves' list is gone (it ended); it is turned no more");
            }
            !gone
        });
        for t in list.iter_mut().filter(|t| t.part != Part::Startup) {
            // `record_fixed`: through its port alone; `SetThreadPriority` would have Wine's server undo half B.
            if t.port.is_some() {
                t.fix(half_b);
                continue;
            }
            if t.handle == 0 {
                continue;
            }
            // SAFETY: a handle of ours to a living thread.
            let ok = unsafe { set(t.handle as *mut c_void, t.given(half_b)) };
            if ok == 0 && matches!(t.part, Part::Record | Part::Main) {
                static REFUSED: AtomicU32 = AtomicU32::new(0);
                if REFUSED.fetch_add(1, Ordering::Relaxed) < 8 {
                    tracing::warn!(thread = t.id, half_b, "VICTORY_METAL_AB=record: the system refused a recording thread's turn; it keeps its priority");
                }
            }
        }
    }

    pub(super) fn set_priority(mode: Mode, thread: *mut c_void, asked: i32) -> i32 {
        // The list is held over the call, so that the halves' thread never
        // sets a thread between the title's ask and its entry's change; and
        // the half is read under it, so that a turn of the halves is either
        // before this ask or sees its entry.
        let mut list = lifted();
        let n = ASKS.fetch_add(1, Ordering::Relaxed) + 1;
        // SAFETY: the title's own handle, 0 for a handle that is not a thread's.
        let id = unsafe { GetThreadId(thread) };
        let candidate = startup_candidate(&mut list, mode, asked, id);
        let starting = candidate.is_some();
        let given = if starting { LOWEST } else { given_in(mode, asked, lifted_now(asked)) };
        // SAFETY: the title's own handle and value, passed on.
        let ok = unsafe { set(thread, given) };
        if ok != 0 && id != 0 {
            ask_of().insert(id, (n, given));
            list.retain(|t| t.id != id);
            // By halves an idle (or below-normal) thread is listed in half A
            // too, with a handle of ours for the halves' thread to turn it by.
            let turned = halves() == Some(asked) && given_in(mode, asked, true) != asked;
            if let Some(entry) = candidate {
                list.push(entry);
            } else if given != asked || turned {
                // SAFETY: a thread's number, of a thread that lives (the title holds a handle to it); null if refused.
                let handle = if turned { (unsafe { OpenThread(THREAD_SET_INFORMATION | SYNCHRONIZE, 0, id) }) as usize } else { 0 };
                if turned && handle == 0 {
                    tracing::warn!(thread = id, asked, "VICTORY_METAL_AB (idle, title): no handle to the thread; it stays as set now");
                }
                list.push(Lifted { id, asked, handle, part: Part::Asked, mac: None, normal: 31, by_half: Default::default(), port: None });
            }
            if turned {
                turn_with_the_halves();
            }
        }
        drop(list);
        if starting && ok != 0 {
            record_line();
        }
        if mode.log && ok != 0 && id != 0 {
            watched(|w| w.entry(id).or_default().asked = Some(asked));
        }
        static SEEN: AtomicU32 = AtomicU32::new(0);
        let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 32 || n.is_power_of_two() || mode.log {
            tracing::info!(
                n,
                thread = id,
                asked,
                given,
                ok,
                "VICTORY_THREAD_PRIORITY: the title set a thread's priority"
            );
        }
        ok
    }

    /// `record` (`victory_gpu::on_title_recording`): the calling thread, one
    /// of the title's, starts a command list's recording, for the first
    /// time (`first`) or the 64th since it was last told. At the first, a
    /// thread at normal is given above normal (in half B alone by halves,
    /// `VICTORY_METAL_AB=record`) and listed; a thread at anything else is
    /// left. At the others a listed thread reads its priority as macOS has
    /// it, for the line.
    ///
    /// `record_high_main`: a recording thread the title set above normal
    /// (the main one) is lifted from there with them, listed as
    /// [`Part::Main`]; looked at at the later calls too, as the title may
    /// set it after its first recording.
    pub(super) fn recording(first: bool) {
        // SAFETY: plain calls on the calling thread.
        let (me, id) = unsafe { (GetCurrentThread(), GetCurrentThreadId()) };
        let main = mode().main;
        let listed = if main { lifted().iter().find(|t| t.id == id).map(|t| t.part) } else { None };
        // SAFETY: as above.
        if first || (main && listed.is_none() && unsafe { get(me) } == ABOVE_NORMAL) {
            let mut list = lifted();
            // SAFETY: as above.
            let (part, asked) = match unsafe { get(me) } {
                NORMAL if first => (Part::Record, NORMAL),
                ABOVE_NORMAL if main => (Part::Main, ABOVE_NORMAL),
                _ => return,
            };
            let by_halves = halves() == Some(NORMAL);
            let given = record_level(mode(), lifted_now(NORMAL));
            // (Read before and after, for the line below, under `record_high` alone.)
            let was = if mode().high { victory_gpu::metal_thread_mac_priority() } else { None };
            // SAFETY: as above.
            if unsafe { set(me, given) } == 0 {
                tracing::warn!(thread = id, "VICTORY_THREAD_PRIORITY=record: a recording thread was not lifted");
                return;
            }
            let handle = handle_of(id);
            if handle == 0 {
                tracing::warn!(thread = id, "VICTORY_THREAD_PRIORITY=record: no handle to the thread; it stays lifted, and by halves as set now");
            }
            // (A thread that ended and whose number this one has is listed no more.)
            list.retain(|t| t.id != id);
            let normal = normal_from(asked, was);
            let mac = victory_gpu::metal_thread_mac_priority();
            let mut thread = Lifted { id, asked, handle, part, mac, normal, by_half: Default::default(), port: None };
            // `record_fixed`: over what Wine's server has just set.
            if mode().fixed && part == Part::Record {
                thread.port = victory_gpu::metal_thread_port().map(|port| (port, false));
                if thread.port.is_none() {
                    tracing::warn!(thread = id, "VICTORY_THREAD_PRIORITY=record_fixed: no port of a recording thread (no Metal bridge?); it stays as record_high has it");
                }
                thread.mac = thread.fix(lifted_now(NORMAL)).or(thread.mac);
            }
            let mac = thread.mac;
            list.push(thread);
            drop(list);
            if by_halves {
                turn_with_the_halves();
            }
            record_line();
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                if part == Part::Record {
                    tracing::info!(thread = id, given, "VICTORY_THREAD_PRIORITY=record: a thread of the title's at normal started recording");
                }
                if mode().high {
                    // SAFETY: as above.
                    let has = unsafe { get(me) };
                    // (A turn of the halves since is said as not taken: the 5 s line has what it is later.)
                    let taken = has == given && mac.is_some_and(|m| m[0] == record_mac(mode(), normal, lifted_now(NORMAL)));
                    tracing::info!(
                        thread = id,
                        ?part,
                        asked,
                        given,
                        has,
                        mac_before = ?was,
                        mac_after = ?mac,
                        by_halves,
                        "VICTORY_THREAD_PRIORITY=record_high: a recording thread set; the system {}",
                        if taken { "took it" } else { "DID NOT take it, or macOS's priority was not read" }
                    );
                }
            }
        } else {
            note_mac(id, listed.unwrap_or(Part::Record));
        }
    }

    /// The calling thread `id`, listed for `part`, reads its priority as
    /// macOS has it, for the line.
    fn note_mac(id: u32, part: Part) {
        if mode().fixed && part == Part::Record {
            note_fixed(id);
            return;
        }
        let mac = victory_gpu::metal_thread_mac_priority();
        if let Some(t) = lifted().iter_mut().find(|t| t.id == id && t.part == part) {
            t.mac = mac;
            if matches!(part, Part::Record | Part::Main) && mode().high {
                let half_b = victory_gpu::ab_half_b();
                let base = mac_base(t.normal, t.given(half_b));
                t.by_half[usize::from(half_b)].read(mac, base);
            }
        }
    }

    /// `record_fixed`: [`note_mac`] of a recording thread, and it is set
    /// again where macOS has another priority for it than it was last given
    /// (Wine's server sets its own at every `SetThreadPriority`). All under
    /// the list's lock, as the halves' turn is: what it was given and what
    /// it has are then of the same half, and nothing is set back wrongly
    /// between the frame's half and the turn, which is up to 20 ms later.
    fn note_fixed(id: u32) {
        let mut list = lifted();
        let Some(t) = list.iter_mut().find(|t| t.id == id && t.part == Part::Record) else { return };
        let Some((port, fixed)) = &t.port else {
            t.mac = victory_gpu::metal_thread_mac_priority();
            return;
        };
        let (mac, fixed) = (port.look(), *fixed);
        let want = record_mac(mode(), t.normal, fixed);
        t.by_half[usize::from(fixed)].read(mac, want);
        t.mac = mac;
        if mac.is_some_and(|m| m[0] != want) {
            SET_AGAIN[0].fetch_add(1, Ordering::Relaxed);
            t.mac = t.fix(fixed).or(mac);
        }
    }

    /// `record_frame` and `record_feed`: the calling thread, one of the
    /// title's, is lifted for `part` from `from` (what the title asked of
    /// it) to `to`, if the title asked that of it; listed with a handle, or
    /// left and said. Once a thread, and again only after the title has
    /// asked a priority of a thread since it last looked (`ASKS`): what the
    /// title asks later is what the thread has.
    fn lift_from_ask(part: Part, from: i32, to: i32, seen: &std::cell::Cell<u64>) {
        let asks = ASKS.load(Ordering::Relaxed);
        // SAFETY: plain calls on the calling thread.
        let (me, id) = unsafe { (GetCurrentThread(), GetCurrentThreadId()) };
        if seen.replace(asks.wrapping_add(1)) == asks.wrapping_add(1) {
            note_mac(id, part);
            return;
        }
        if part == Part::Orderer && let Some(promoted) = promote_startup_reader(id) {
            if promoted {
                note_mac(id, part);
                report_lift(part, id, from, to);
            } else {
                seen.set(0); // retry an unsuccessful promotion
            }
            return;
        }
        // Calls to the system outside the list's lock (Lada's P.1): what it has, read first.
        let mine = ask_of().get(&id).copied();
        // SAFETY: as above.
        let has = unsafe { get(me) };
        // What the title asked of it: what it was listed with, else what it has.
        let listed = lifted().iter().find(|t| t.id == id).map(|t| (t.part, t.asked));
        if listed.is_some_and(|(p, _)| p == part) {
            return;
        }
        let asked = listed.map_or(has, |(_, asked)| asked);
        if listed.is_some() || asked != from {
            left(part, id, asked);
            return;
        }
        // SAFETY: as above.
        if unsafe { set(me, to) } == 0 {
            tracing::warn!(thread = id, ?part, "VICTORY_THREAD_PRIORITY: a thread was not lifted");
            return;
        }
        let handle = handle_of(id);
        // With no handle of ours its number could go to another thread while listed (N-340): not kept (Lada's P.5).
        if handle == 0 {
            let _list = lifted();
            let latest = ask_of().get(&id).copied();
            let restore = if latest == mine { asked } else { latest.map_or(asked, |l| l.1) };
            // SAFETY: as above. A newer priority request has precedence.
            unsafe { set(me, restore) };
            seen.set(0);
            tracing::warn!(thread = id, ?part, "VICTORY_THREAD_PRIORITY: no handle to the thread; its lift is undone");
            return;
        }
        let mac = victory_gpu::metal_thread_mac_priority();
        let mut list = lifted();
        // (The title may have set it between: what it asks is what it has, and its entry stays out.)
        let latest = ask_of().get(&id).copied();
        if latest.map(|l| l.0) != mine.map(|m| m.0) {
            // SAFETY: as above: what the title's last ask gave it (it is looked at again at its next call).
            unsafe { set(me, latest.map_or(asked, |l| l.1)) };
            drop(list);
            seen.set(0);
            // SAFETY: ours, unlisted.
            unsafe { CloseHandle(handle as *mut c_void) };
            return;
        }
        list.retain(|t| t.id != id);
        list.push(Lifted { id, asked, handle, part, mac, normal: 31, by_half: Default::default(), port: None });
        if part == Part::Orderer && mode().high && floor() == Floor::Order {
            finish_startup(&mut list, "first order");
        }
        drop(list);
        report_lift(part, id, asked, to);
    }

    fn report_lift(part: Part, id: u32, asked: i32, to: i32) {
        let again = {
            let mut ever = EVER.lock().unwrap_or_else(|e| e.into_inner());
            let again = ever.contains(&(part, id));
            if !again {
                ever.push((part, id));
            }
            again
        };
        if again {
            AGAIN[usize::from(part == Part::Orderer)].fetch_add(1, Ordering::Relaxed);
        }
        record_line();
        tracing::info!(thread = id, ?part, asked, given = to, again, "VICTORY_THREAD_PRIORITY: a thread of the title's is lifted");
    }

    /// Threads lifted for `record_frame` and `record_feed` so far, by part
    /// and number; and lifts of a thread lifted before (the title had set it
    /// again since), frame threads then orderers, since the last line.
    static EVER: Mutex<Vec<(Part, u32)>> = Mutex::new(Vec::new());
    static AGAIN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

    /// `feed_tick`: the calling thread, one of ours, reads its priority as
    /// macOS has it every 64th call.
    pub(super) fn note_ours() {
        thread_local! {
            static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        if N.with(|n| n.replace(n.get().wrapping_add(1))) % 64 != 63 {
            return;
        }
        // SAFETY: a plain query.
        let id = unsafe { GetCurrentThreadId() };
        let mac = victory_gpu::metal_thread_mac_priority();
        if let Some(t) = OURS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|t| t.1 == id) {
            t.2 = mac;
        }
    }

    /// `record_frame` (`victory_gpu::on_title_present`): the calling thread,
    /// one of the title's, presents, for the first time or the 64th since it
    /// was last told. Above normal as the title set it, it runs highest.
    pub(super) fn presenting(_first: bool) {
        thread_local! {
            static SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        SEEN.with(|seen| lift_from_ask(Part::Frame, ABOVE_NORMAL, HIGHEST, seen));
    }

    /// `record_feed`: the calling thread, one of the title's, orders a read.
    /// Idle as the title set it, it runs at normal. Looked at once a thread,
    /// and again after the title has asked a priority since (no call to the
    /// system on the other orders); its priority as macOS has it read every
    /// 64th order.
    pub(super) fn ordering() {
        thread_local! {
            static SEEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
            static ORDERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let asks = ASKS.load(Ordering::Relaxed);
        let fresh = SEEN.with(|seen| seen.get() == asks.wrapping_add(1));
        let n = ORDERS.with(|o| o.replace(o.get().wrapping_add(1)));
        if fresh && n % 64 != 0 {
            return;
        }
        SEEN.with(|seen| lift_from_ask(Part::Orderer, IDLE, NORMAL, seen));
    }

    /// `record_feed_pool`, `record_all_pool`: every thread of rayon's global
    /// pool runs above normal, and is in the line as "rayon".
    pub(super) fn raise_pool() {
        victory_gpu::pool_threads(|| raise_ours("rayon", ABOVE_NORMAL));
    }

    /// The pool's threads read their priority as macOS has it again (the
    /// line's thread, every 5 s).
    fn note_pool() {
        victory_gpu::pool_threads(|| {
            // SAFETY: a plain query.
            let id = unsafe { GetCurrentThreadId() };
            let mac = victory_gpu::metal_thread_mac_priority();
            if let Some(t) = OURS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|t| t.1 == id) {
                t.2 = mac;
            }
        });
    }

    /// `record_feed`: the calling thread, one of ours (`part`), runs at `to`
    /// (above normal; a DirectStorage worker with `record_fixed` highest)
    /// from its start on, and is said in the line.
    pub(super) fn raise_ours(part: &'static str, to: i32) {
        // SAFETY: plain calls on our own thread.
        let (ok, id) = unsafe { (set(GetCurrentThread(), to), GetCurrentThreadId()) };
        if ok == 0 {
            tracing::warn!(part, "VICTORY_THREAD_PRIORITY: a thread of ours was not raised");
            return;
        }
        OURS.lock().unwrap_or_else(|e| e.into_inner()).push((part, id, victory_gpu::metal_thread_mac_priority()));
        record_line();
    }

    /// `record`'s words for the line (`value`: the switch's value): how many
    /// recording threads are lifted and each with its priority as macOS has
    /// it, by number; then, if any, the others lifted, by part (`listed`:
    /// part, number, asked, given, mac), ours (`ours`), and those left.
    pub(super) fn record_words(
        value: &str,
        mut threads: Vec<(u32, Option<[u32; 2]>)>,
        listed: &[(Part, u32, i32, i32, Option<[u32; 2]>)],
        ours: &[(&'static str, u32, Option<[u32; 2]>)],
        left: &[(Part, u32, i32)],
    ) -> String {
        let mac = |mac: &Option<[u32; 2]>| mac.map_or("mac not read".to_owned(), |[base, current]| format!("mac {base}/{current}"));
        threads.sort_unstable();
        let each: Vec<String> = threads.iter().map(|(id, m)| format!("{id} ({})", mac(m))).collect();
        let mut line = format!("VICTORY_THREAD_PRIORITY={value} (5 s): recording threads lifted {}: {}", each.len(), each.join(", "));
        for (part, name) in [(Part::Main, "main recording thread"), (Part::Frame, "frame thread"), (Part::Orderer, "read orderer")] {
            let these: Vec<String> = listed
                .iter()
                .filter(|l| l.0 == part)
                .map(|(_, id, asked, given, m)| format!("{id} (asked {asked}, given {given}, {})", mac(m)))
                .collect();
            if !these.is_empty() {
                line += &format!("; {name}s lifted {}: {}", these.len(), these.join(", "));
            }
        }
        if !ours.is_empty() {
            let each: Vec<String> = ours.iter().map(|(part, id, m)| format!("{part} {id} ({})", mac(m))).collect();
            line += &format!("; ours lifted {}: {}", each.len(), each.join(", "));
        }
        if !left.is_empty() {
            let each: Vec<String> = left.iter().map(|(part, id, asked)| format!("{part:?} {id} (asked {asked})")).collect();
            line += &format!("; left as the title set them: {}", each.join(", "));
        }
        line
    }

    /// Starts the thread that says `record`'s line every 5 s; a thread
    /// that is gone is of the lifted no more.
    fn record_line() {
        static LINE: std::sync::Once = std::sync::Once::new();
        LINE.call_once(|| {
            let line = || {
                loop {
                    std::thread::sleep(Duration::from_secs(5));
                    // Other titles may never use an idle thread for reads.
                    // Reuse this existing tick, never leave the floor on in play.
                    startup_tick(victory_gpu::queue::last_presented().1);
                    let mut list = lifted();
                    // A thread of `record`'s family that ended goes (its handle is closed with it).
                    // SAFETY: handles of ours, open while listed; a wait of no time.
                    list.retain(|t| t.part == Part::Asked || t.handle == 0 || unsafe { WaitForSingleObject(t.handle as *mut c_void, 0) } != WAIT_OBJECT_0);
                    // One listed with no handle of ours (OpenThread refused): it goes when its number names no thread (Lada's P.3).
                    // SAFETY: a thread's number; null if there is none; closed once.
                    list.retain(|t| {
                        t.part == Part::Asked || t.handle != 0 || {
                            let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, t.id) };
                            !h.is_null() && unsafe { CloseHandle(h) } != 0
                        }
                    });
                    let threads: Vec<(u32, Option<[u32; 2]>)> = list.iter().filter(|t| t.part == Part::Record).map(|t| (t.id, t.mac)).collect();
                    // (`record_high` by halves: what each read of its own level in either half; the counts start again.)
                    let normal = list.iter().find(|t| matches!(t.part, Part::Record | Part::Main)).map_or(31, |t| t.normal);
                    let levels: Option<Vec<(u32, [Levels; 2])>> = (mode().high && halves() == Some(NORMAL))
                        .then(|| list.iter_mut().filter(|t| matches!(t.part, Part::Record | Part::Main)).map(|t| (t.id, std::mem::take(&mut t.by_half))).collect());
                    let others: Vec<_> = list.iter().filter(|t| matches!(t.part, Part::Main | Part::Frame | Part::Orderer)).map(|t| (t.part, t.id, t.asked, t.given(true), t.mac)).collect();
                    drop(list);
                    if mode().pool {
                        note_pool();
                    }
                    let ours = OURS.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let left = LEFT.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let again = AGAIN.each_ref().map(|a| a.swap(0, Ordering::Relaxed));
                    let mut words = record_words(value_name(mode()), threads, &others, &ours, &left);
                    if let Some(levels) = levels.filter(|l| !l.is_empty()) {
                        words += &level_words(mode(), normal, levels);
                    }
                    if mode().fixed {
                        let [again, refused] = SET_AGAIN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                        words += &format!("; recording threads not at their level and set again (5 s): {again}, refused by macOS {refused}");
                    }
                    if again != [0; 2] {
                        words += &format!("; lifted again after the title set them since (5 s): frame threads {}, read orderers {}", again[0], again[1]);
                    }
                    tracing::info!("{words}");
                }
            };
            if std::thread::Builder::new().name("victory record priorities".into()).spawn(line).is_err() {
                // Nothing would end the floor later.
                finish_startup(&mut lifted(), "no thread to end it");
                tracing::warn!("VICTORY_THREAD_PRIORITY=record: its line's thread did not start");
            }
        });
    }

    pub(super) fn get_priority(thread: *mut c_void) -> i32 {
        // Observe the host priority and its advertised value at the same
        // point in a startup restoration or a new request by the title.
        let list = lifted();
        // SAFETY: the title's own handle, passed on.
        let now = unsafe { get(thread) };
        // SAFETY: as above.
        let id = unsafe { GetThreadId(thread) };
        if id == 0 || !matches!(now, ABOVE_NORMAL | LOWEST | HIGHEST | NORMAL) {
            return now;
        }
        let asked = list.iter().find(|t| t.id == id).map(|t| t.asked);
        read_back(now, asked)
    }

    /// A thread under `log`: the last priority the title gave it, its orders
    /// and submits since the last line, and its processor time (100 ns) as it
    /// measured it itself, with when: at the last line's end, and last.
    #[derive(Default)]
    struct Watched {
        asked: Option<i32>,
        ordered: [u64; 2],
        was: Option<(Instant, u64)>,
        is: Option<(Instant, u64)>,
        /// Its priority as macOS has it, base and current, as it last read it.
        mac: Option<[u32; 2]>,
        /// By halves: its orders, submits and time by half.
        halves: Halves,
    }

    /// The calling thread's processor time (100 ns), if it can be known.
    pub(super) fn own_time() -> Option<u64> {
        victory_gpu::metal_thread_cpu_ns().map(|ns| ns / 100)
    }

    /// Looks at the threads under `log`; the first look starts the thread
    /// that says the line.
    fn watched<T>(look: impl FnOnce(&mut HashMap<u32, Watched>) -> T) -> T {
        static WATCHED: Mutex<Option<HashMap<u32, Watched>>> = Mutex::new(None);
        static LINE: std::sync::Once = std::sync::Once::new();
        LINE.call_once(|| {
            let line = || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    watched(say);
                }
            };
            if std::thread::Builder::new().name("victory priorities".into()).spawn(line).is_err() {
                tracing::warn!("VICTORY_THREAD_PRIORITY=log: its thread did not start");
            }
        });
        look(WATCHED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
    }

    pub(super) fn ordered(submit: bool) {
        // SAFETY: a plain call.
        let id = unsafe { GetCurrentThreadId() };
        watched(|w| {
            let t = w.entry(id).or_default();
            t.ordered[usize::from(submit)] += 1;
            let half = halves().is_some().then(|| usize::from(victory_gpu::ab_half_b()));
            if let Some(half) = half {
                t.halves[half][usize::from(submit)] += 1;
            }
            // (Not at each of thousands of orders.)
            if t.is.is_none_or(|(at, _)| at.elapsed() >= Duration::from_millis(50))
                && let Some(time) = own_time()
            {
                // By half: the time since its last reading goes to the half
                // it is read in (readings are 50 ms apart or more, a half
                // seconds long).
                if let (Some(half), Some((at, before))) = (half, t.is) {
                    t.halves[half][2] += time.saturating_sub(before);
                    t.halves[half][3] += at.elapsed().as_nanos() as u64;
                }
                t.is = Some((Instant::now(), time));
                t.was = t.was.or(t.is);
                t.mac = victory_gpu::metal_thread_mac_priority();
            }
        });
    }

    /// The line: threads below normal, and those that ordered reads. One that
    /// is gone is forgotten.
    fn say(threads: &mut HashMap<u32, Watched>) {
        let mut said = Vec::new();
        threads.retain(|&id, t| {
            // SAFETY: a thread's number; null if there is none.
            let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
            if handle.is_null() {
                return false;
            }
            // SAFETY: an open handle, closed once.
            let now = unsafe {
                let now = get(handle);
                CloseHandle(handle);
                now
            };
            // Between its first and last order of the window.
            let percent = match (t.was, t.is) {
                (Some((from, was)), Some((to, is))) if to > from + Duration::from_millis(500) => {
                    Some(is.saturating_sub(was) as f64 / 1e5 / to.duration_since(from).as_secs_f64())
                }
                _ => None,
            };
            t.was = t.is;
            let ordered = std::mem::take(&mut t.ordered);
            let halves = std::mem::take(&mut t.halves);
            if now < 0 || t.asked.is_some_and(|a| a < 0) || ordered != [0; 2] {
                let by_half = if super::halves().is_some() { half_words(&halves) } else { String::new() };
                said.push((id, super::words(id, t.asked, now, t.mac, percent, ordered) + &by_half));
            }
            true
        });
        said.sort_unstable();
        if !said.is_empty() {
            let said: Vec<String> = said.into_iter().map(|(_, s)| s).collect();
            tracing::info!("thread priorities (5 s; of one processor; reads ordered): {}", said.join("; "));
        }
    }

    pub(super) fn raise_current() {
        // SAFETY: a plain call on our own thread.
        if unsafe { set(GetCurrentThread(), ABOVE_NORMAL) } == 0 {
            tracing::warn!("VICTORY_THREAD_PRIORITY: a dstorage worker was not raised");
        }
    }
}

#[cfg(not(windows))]
mod host {
    use std::ffi::c_void;

    use super::Mode;

    pub(super) fn set_priority(_: Mode, _: *mut c_void, _: i32) -> i32 {
        0
    }

    pub(super) fn get_priority(_: *mut c_void) -> i32 {
        0
    }

    #[allow(dead_code)]
    pub(super) fn raise_current() {}

    pub(super) fn ordered(_: bool) {}

    pub(super) fn ordering() {}

    pub(super) fn note_ours() {}

    #[allow(dead_code)]
    pub(super) fn raise_ours(_: &'static str, _: i32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_values_turn_it_on() {
        assert_eq!(parse(None), Mode::default());
        assert_eq!(parse(Some("")), Mode::default());
        assert_eq!(parse(Some("1")), Mode::default());
        assert_eq!(parse(Some("ours")), Mode::default());
        assert_eq!(parse(Some("title")), mode_of(true, false));
        assert_eq!(parse(Some(" title_ds ")), mode_of(true, true));
        assert_eq!(parse(Some("ds")), mode_of(false, true));
        assert_eq!(parse(Some("DS")), Mode::default());
    }

    /// `log` lifts nothing, and says a thread's numbers.
    #[test]
    fn log_changes_no_priority() {
        let log = parse(Some("log"));
        assert!(log.log && !log.title && !log.streaming);
        for p in [-15, BELOW_NORMAL, 0, 15] {
            assert_eq!(given(log, p), p);
        }
        assert_eq!(words(40, Some(-15), -15, None, Some(0.25), [3, 1]), "40 (asked -15, has -15) 0.2% orders 3 submits 1");
        assert_eq!(words(7, None, 0, None, None, [0, 0]), "7 (asked -, has 0) time not known orders 0 submits 0");
        assert_eq!(
            words(564, Some(-15), -15, Some([0, 4]), Some(2.25), [9, 0]),
            "564 (asked -15, has -15, mac 0/4) 2.2% orders 9 submits 0"
        );
    }

    /// Under `ds` the title's threads keep what it asks for: the workers
    /// alone are raised.
    #[test]
    fn ds_lifts_no_title_thread() {
        let ds = parse(Some("ds"));
        assert!(ds.streaming && !ds.title);
        for p in [-15, -2, BELOW_NORMAL, 0, ABOVE_NORMAL, 2, 15] {
            assert_eq!(given(ds, p), p);
        }
    }

    /// `idle`: -15 becomes -2 and nothing else changes; by halves only in
    /// half B; the title reads back what it asked.
    #[test]
    fn idle_lifts_the_idle_threads_alone() {
        let idle = parse(Some("idle"));
        assert!(idle.idle && idle.log && !idle.title && !idle.streaming);
        for p in [LOWEST, BELOW_NORMAL, 0, ABOVE_NORMAL, 2, 15] {
            assert_eq!(given(idle, p), p);
        }
        assert_eq!((given(idle, IDLE), given_in(idle, IDLE, true), given_in(idle, IDLE, false)), (LOWEST, LOWEST, IDLE));
        assert_eq!(given(parse(Some("title")), IDLE), IDLE);
        // What the title reads back: its ask while the thread has what that ask is given.
        assert_eq!((read_back(LOWEST, Some(IDLE)), read_back(IDLE, Some(IDLE))), (IDLE, IDLE));
        assert_eq!((read_back(ABOVE_NORMAL, Some(BELOW_NORMAL)), read_back(0, Some(BELOW_NORMAL))), (BELOW_NORMAL, 0));
        assert_eq!((read_back(LOWEST, None), read_back(LOWEST, Some(BELOW_NORMAL)), read_back(ABOVE_NORMAL, Some(IDLE))), (LOWEST, LOWEST, ABOVE_NORMAL));
        // A thread's halves in the line: 2 % of a processor over 2 s, 10 % over 3 s.
        let halves = [[40, 3, 400_000, 2_000_000_000], [900, 60, 3_000_000, 3_000_000_000]];
        assert_eq!(half_words(&halves), " [half A: orders 40 submits 3 2.0%; half B: orders 900 submits 60 10.0%]");
        assert_eq!(half_words(&[[0; 4]; 2]), " [half A: orders 0 submits 0 time not known; half B: orders 0 submits 0 time not known]");
    }

    /// A thread the title sets idle runs at lowest, the title reads back
    /// idle, and a later ask is kept as asked.
    #[test]
    #[cfg(windows)]
    fn an_idle_thread_runs_at_lowest_and_reads_back_idle() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        if std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "idle") {
            println!("SKIPPED an_idle_thread_runs_at_lowest_and_reads_back_idle: by halves (VICTORY_METAL_AB=idle) the frame's half says which");
            return;
        }
        std::thread::spawn(|| {
            let idle = parse(Some("idle"));
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(idle, me, IDLE), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, LOWEST);
            assert_eq!(host::get_priority(me), IDLE);
            assert_ne!(host::set_priority(idle, me, LOWEST), 0);
            assert_eq!(host::get_priority(me), LOWEST, "the title's own -2 reads back as -2");
            assert_ne!(host::set_priority(idle, me, 0), 0);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (0, 0));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_startup_window_ends_with_what_it_is_for() {
        let over = |floor, seconds, draws| startup_over(floor, std::time::Duration::from_secs(seconds), draws);
        assert_eq!([over(Floor::Order, 1, 1), over(Floor::Order, 29, 5)], [None, None]);
        assert_eq!([over(Floor::Order, 1, 6), over(Floor::Order, 200, 6)], [Some("menu drawn"); 2]);
        assert_eq!(over(Floor::Order, 30, 1), Some("time"));
        // Neither a black start, a menu left open nor a loading picture ends it: the second black start stood for 340 s.
        assert_eq!([over(Floor::World, 340, 1), over(Floor::World, 3600, 13)], [None, None]);
        assert_eq!(over(Floor::World, 45, 500), Some("world drawn"));
        assert_eq!(over(Floor::Always, 3600, 2500), None);
        assert_eq!([parse_floor(None), parse_floor(Some("order")), parse_floor(Some("1"))], [Floor::Order; 3]);
        assert_eq!([parse_floor(Some(" world ")), parse_floor(Some("always"))], [Floor::World, Floor::Always]);
    }

    /// Runs `test` alone in a process of its own, with this startup floor;
    /// true in that process. There is one startup per process, and other
    /// priority tests can also order a read.
    #[cfg(windows)]
    fn in_own_process(test: &str, floor: Option<&str>) -> bool {
        if std::env::var_os("SEBMAC_READER_TEST_CHILD").is_some() {
            return true;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([test, "--test-threads=1", "--include-ignored", "--nocapture"])
            .env("SEBMAC_READER_TEST_CHILD", "1")
            .env("VICTORY_THREAD_PRIORITY", "record_high")
            .env_remove("VICTORY_STARTUP_FLOOR")
            .env_remove("VICTORY_METAL_AB");
        if let Some(floor) = floor {
            child.env("VICTORY_STARTUP_FLOOR", floor);
        }
        let output = child.output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && said.contains("1 passed;"), "{output:?}");
        said.lines().filter(|l| l.starts_with("idle-floor:")).for_each(|l| println!("\n{l}"));
        false
    }

    /// The order of events in the two black starts of 25 December: the title
    /// makes two idle threads, one orders the first read, and the other is
    /// still needed before the menu. With `VICTORY_STARTUP_FLOOR=world` it
    /// stays schedulable until the world is drawn, then has what the title
    /// asked.
    #[test]
    #[cfg(windows)]
    fn idle_threads_stay_schedulable_until_the_world() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        if !in_own_process("idle_threads_stay_schedulable_until_the_world", Some("world")) {
            return;
        }
        let high = parse(Some("record_high"));
        std::thread::spawn(move || {
            let parked = [(); 3].map(|()| std::thread::spawn(|| std::thread::park_timeout(std::time::Duration::from_secs(15))));
            // SAFETY: this thread's pseudo-handle, and live handles below.
            let me = unsafe { GetCurrentThread() };
            let level = |h| (unsafe { real(h) }, host::get_priority(h));
            let [peer, revised, late] = parked.each_ref().map(|t| t.as_raw_handle());
            for handle in [me, peer, revised] {
                assert_ne!(host::set_priority(high, handle, IDLE), 0);
                assert_eq!(level(handle), (LOWEST, IDLE));
            }
            host::ordering();
            assert_eq!(level(me), (NORMAL, IDLE));
            // Here v0.1.4 set the other one back to idle, seconds before a menu.
            assert_eq!(level(peer), (LOWEST, IDLE));
            // Boot pictures and menus do not end the floor, and an idle thread made meanwhile has it too.
            host::startup_tick(3);
            host::startup_tick(13);
            assert_ne!(host::set_priority(high, late, IDLE), 0);
            assert_eq!([level(peer), level(late)], [(LOWEST, IDLE); 2]);
            // What the title asks later goes before it.
            assert_ne!(host::set_priority(high, revised, ABOVE_NORMAL), 0);
            host::startup_tick(2500);
            assert_eq!([level(peer), level(late)], [(IDLE, IDLE); 2]);
            assert_eq!([level(me), level(revised)], [(NORMAL, IDLE), (ABOVE_NORMAL, ABOVE_NORMAL)]);
            // Over once is over: neither a frame with fewer draws nor a new idle ask brings it back.
            host::startup_tick(3);
            assert_ne!(host::set_priority(high, late, IDLE), 0);
            assert_eq!(level(late), (IDLE, IDLE));
            for thread in parked {
                thread.thread().unpark();
                thread.join().unwrap();
            }
        })
        .join()
        .unwrap();
    }

    /// The other idle thread of the title is handed work after the first
    /// read was ordered, as in a start: how long until it begins.
    /// `tools/macos/tests/idle-floor.sh` runs this with the efficiency cores
    /// full and judges what it prints, under the floor of `SEBMAC_FLOOR`.
    #[test]
    #[ignore = "a measurement: run tools/macos/tests/idle-floor.sh"]
    #[cfg(windows)]
    fn the_other_idle_thread_gets_its_turn() {
        use std::os::windows::io::AsRawHandle;
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Threading::GetCurrentThread;
        let floor = std::env::var("SEBMAC_FLOOR").ok();
        if !in_own_process("the_other_idle_thread_gets_its_turn", floor.as_deref()) {
            return;
        }
        let high = parse(Some("record_high"));
        let (work, order) = channel::<Instant>();
        let (began, wait) = channel::<Duration>();
        let other = std::thread::spawn(move || order.iter().for_each(|handed| began.send(handed.elapsed()).unwrap()));
        std::thread::spawn(move || {
            // SAFETY: this thread's pseudo-handle.
            let me = unsafe { GetCurrentThread() };
            for handle in [me, other.as_raw_handle()] {
                assert_ne!(host::set_priority(high, handle, IDLE), 0);
            }
            host::ordering();
            let (start, mut longest, mut turns) = (Instant::now(), Duration::ZERO, 0);
            while start.elapsed() < Duration::from_secs(2) {
                work.send(Instant::now()).unwrap();
                longest = longest.max(wait.recv().unwrap());
                turns += 1;
            }
            drop(work);
            other.join().unwrap();
            println!("\nidle-floor: {turns} turns, the longest wait {:.1} ms", longest.as_secs_f64() * 1e3);
        })
        .join()
        .unwrap();
    }

    /// Reproduce the scheduling gap before an idle thread can reach its
    /// own first DirectStorage call. Check the real and advertised levels
    /// at each transition, including an unrelated thread and a new ask.
    #[test]
    #[cfg(windows)]
    fn startup_reader_is_schedulable_before_its_first_order() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        if !in_own_process("startup_reader_is_schedulable_before_its_first_order", None) {
            return;
        }
        let high = parse(Some("record_high"));
        std::thread::spawn(move || {
            let other = std::thread::spawn(|| std::thread::park_timeout(std::time::Duration::from_secs(15)));
            let changed = std::thread::spawn(|| std::thread::park_timeout(std::time::Duration::from_secs(15)));
            // SAFETY: this thread's pseudo-handle, and live handles below.
            let me = unsafe { GetCurrentThread() };
            let level = |h| (unsafe { real(h) }, host::get_priority(h));
            let peer = other.as_raw_handle();
            let revised = changed.as_raw_handle();
            for handle in [me, peer, revised] {
                assert_ne!(host::set_priority(high, handle, IDLE), 0);
                assert_eq!(level(handle), (LOWEST, IDLE));
            }
            assert_ne!(host::set_priority(high, revised, ABOVE_NORMAL), 0);
            host::ordering();
            assert_eq!(level(me), (NORMAL, IDLE));
            assert_eq!(level(peer), (IDLE, IDLE));
            assert_eq!(level(revised), (ABOVE_NORMAL, ABOVE_NORMAL));
            // A later idle ask is no longer provisional. A new title ask
            // also supersedes the first reader's lift.
            assert_ne!(host::set_priority(high, revised, IDLE), 0);
            assert_eq!(level(revised), (IDLE, IDLE));
            for handle in [me, peer, revised] {
                assert_ne!(host::set_priority(high, handle, NORMAL), 0);
                assert_eq!(level(handle), (NORMAL, NORMAL));
            }
            other.thread().unpark();
            changed.thread().unpark();
            other.join().unwrap();
            changed.join().unwrap();
        })
        .join()
        .unwrap();
    }

    /// `title` by halves (`VICTORY_METAL_AB=title`): +1 in half B alone; the
    /// halves' names go with their own switch alone.
    #[test]
    fn title_by_halves_lifts_in_half_b_alone() {
        let (title, idle) = (parse(Some("title")), parse(Some("idle")));
        assert_eq!((given_in(title, BELOW_NORMAL, true), given_in(title, BELOW_NORMAL, false)), (ABOVE_NORMAL, BELOW_NORMAL));
        assert_eq!(given_in(parse(Some("title_ds")), BELOW_NORMAL, false), BELOW_NORMAL);
        assert_eq!((given_in(title, IDLE, true), given_in(title, 0, true)), (IDLE, 0));
        assert_eq!((halves_named(title, Some(" title ")), halves_named(parse(Some("title_ds")), Some("title"))), (Some(BELOW_NORMAL), Some(BELOW_NORMAL)));
        assert_eq!((halves_named(title, Some("idle")), halves_named(idle, Some("title")), halves_named(title, None)), (None, None, None));
        assert_eq!((halves_named(idle, Some("idle")), halves_named(Mode::default(), Some("title"))), (Some(IDLE), None));
    }

    #[test]
    fn record_is_a_value_of_its_own() {
        let record = parse(Some("record"));
        assert_eq!(record, Mode { record: true, ..Mode::default() });
        // No ask of the title's is given otherwise with it.
        for asked in [IDLE, LOWEST, BELOW_NORMAL, NORMAL, ABOVE_NORMAL, 2, 15] {
            assert_eq!((given_in(record, asked, true), given_in(record, asked, false)), (asked, asked));
        }
        assert_eq!((halves_named(record, Some("record")), halves_named(record, Some("title"))), (Some(NORMAL), None));
        assert_eq!(halves_named(parse(Some("title")), Some("record")), None);
        // A thread lifted from normal reads back normal; one the title set above normal itself is not listed.
        assert_eq!((read_back(ABOVE_NORMAL, Some(NORMAL)), read_back(ABOVE_NORMAL, None), read_back(NORMAL, Some(NORMAL))), (NORMAL, ABOVE_NORMAL, NORMAL));
    }

    /// `record_frame`, `record_feed`, `record_all`: `record` and their own
    /// lifts; they ask nothing else of the title's asks, and their threads
    /// read back what the title asked.
    #[test]
    fn records_kin_are_values_of_their_own() {
        let (frame, feed, all) = (parse(Some("record_frame")), parse(Some(" record_feed ")), parse(Some("record_all")));
        assert_eq!(frame, Mode { record: true, frame: true, ..Mode::default() });
        assert_eq!(feed, Mode { record: true, feed: true, ..Mode::default() });
        assert_eq!(all, Mode { record: true, frame: true, feed: true, ..Mode::default() });
        assert_eq!(parse(Some("record_both")), Mode::default());
        // With the pool: as their kin, and rayon's pool lifted too.
        let (feed_pool, all_pool) = (parse(Some("record_feed_pool")), parse(Some("record_all_pool")));
        assert_eq!(feed_pool, Mode { pool: true, ..feed });
        assert_eq!(all_pool, Mode { pool: true, ..all });
        assert_eq!([value_name(feed_pool), value_name(all_pool)], ["record_feed_pool", "record_all_pool"]);
        assert_eq!(parse(Some("record_pool")), Mode::default());
        assert_eq!([value_name(parse(Some("record"))), value_name(frame), value_name(feed), value_name(all)], ["record", "record_frame", "record_feed", "record_all"]);
        for mode in [frame, feed, all] {
            for asked in [IDLE, LOWEST, BELOW_NORMAL, NORMAL, ABOVE_NORMAL, HIGHEST, 15] {
                assert_eq!(given_in(mode, asked, true), asked);
            }
            assert_eq!(halves_named(mode, Some("record")), Some(NORMAL));
        }
        // The frame thread lifted from above normal reads above normal; the orderer lifted from idle reads idle.
        assert_eq!((read_back(HIGHEST, Some(ABOVE_NORMAL)), read_back(HIGHEST, None)), (ABOVE_NORMAL, HIGHEST));
        assert_eq!((read_back(NORMAL, Some(IDLE)), read_back(NORMAL, None), read_back(LOWEST, Some(IDLE))), (IDLE, NORMAL, IDLE));
    }

    /// `record_high`: `record_all_pool` with the recording threads a step
    /// higher; by halves half A is `record_all_pool`'s level, and `record`'s
    /// own halves are what they were.
    #[test]
    fn record_high_is_record_all_pool_with_the_recording_threads_highest() {
        let (high, base, record) = (parse(Some("record_high")), parse(Some("record_all_pool")), parse(Some("record")));
        assert_eq!(high, Mode { high: true, ..base });
        let main = parse(Some("record_high_main"));
        assert_eq!(main, Mode { main: true, ..high });
        assert_eq!([value_name(high), value_name(main), value_name(base)], ["record_high", "record_high_main", "record_all_pool"]);
        assert_eq!(halves_named(high, Some("record")), Some(NORMAL));
        let levels = |mode| [record_level(mode, false), record_level(mode, true)];
        assert_eq!([levels(high), levels(base), levels(record)], [[ABOVE_NORMAL, HIGHEST], [NORMAL, ABOVE_NORMAL], [NORMAL, ABOVE_NORMAL]]);
        for asked in [IDLE, LOWEST, BELOW_NORMAL, NORMAL, ABOVE_NORMAL, HIGHEST, 15] {
            assert_eq!(given_in(high, asked, true), asked, "no ask of the title's is given otherwise");
        }
        // The title reads normal for them in both halves, and its own +2 for a thread it set so.
        assert_eq!((read_back(HIGHEST, Some(NORMAL)), read_back(ABOVE_NORMAL, Some(NORMAL)), read_back(HIGHEST, None)), (NORMAL, NORMAL, HIGHEST));
        // The line by halves: a read not at its half's level is counted, one not made is not.
        let mut threads = [[Levels::default(); 2]; 2];
        threads[0][0].read(Some([40, 40]), 36);
        threads[0][0].read(Some([36, 35]), 36);
        threads[0][1].read(Some([40, 41]), 40);
        threads[0][1].read(None, 40);
        assert_eq!(
            level_words(high, 31, vec![(9, threads[1]), (4, threads[0])]),
            "; recording threads by half (A 36, B 40): 4 A mac 36/35 (reads 2, not at the half's level 1) B mac 40/41 (reads 1, not at the half's \
             level 0), 9 A not read B not read"
        );
    }

    #[test]
    fn recording_priorities_follow_the_task_base() {
        for normal in [26, 31] {
            let expected = [normal, normal + 5, normal + 9];
            assert_eq!([NORMAL, ABOVE_NORMAL, HIGHEST].map(|p| mac_base(normal, p)), expected);
            assert_eq!(normal_from(NORMAL, Some([normal, normal + 1])), normal);
            assert_eq!(normal_from(ABOVE_NORMAL, Some([normal + 5, normal])), normal);
        }
        assert_eq!(normal_from(NORMAL, None), 31);
    }

    /// The system's own answer (`record_high`): a thread set to each of the
    /// levels has the priority macOS is said to give for it, set by itself
    /// and set by another thread through a handle, as the halves do.
    #[test]
    #[cfg(windows)]
    fn macos_gives_a_recording_thread_the_levels_the_line_names() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_SET_INFORMATION};
        if victory_gpu::metal_thread_mac_priority().is_none() {
            println!("SKIPPED macos_gives_a_recording_thread_the_levels_the_line_names: no Metal bridge");
            return;
        }
        // SAFETY: a plain query.
        let id = unsafe { GetCurrentThreadId() };
        // SAFETY: self only. Calibrate with the same handle used below.
        assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), NORMAL) }, 0);
        let normal = victory_gpu::metal_thread_mac_priority().expect("normal")[0];
        for priority in [HIGHEST, ABOVE_NORMAL, NORMAL] {
            // SAFETY: the pseudo-handle of this thread.
            assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), priority) }, 0);
            assert_eq!(victory_gpu::metal_thread_mac_priority().map(|m| m[0]), Some(mac_base(normal, priority)), "set by itself to {priority}");
        }
        for priority in [HIGHEST, ABOVE_NORMAL, HIGHEST, NORMAL] {
            let ok = std::thread::spawn(move || {
                // SAFETY: a living thread's number (the test's own, which waits here); closed once.
                unsafe {
                    let handle = OpenThread(THREAD_SET_INFORMATION, 0, id);
                    let ok = SetThreadPriority(handle, priority);
                    windows_sys::Win32::Foundation::CloseHandle(handle);
                    ok
                }
            })
            .join()
            .unwrap();
            assert_ne!(ok, 0);
            assert_eq!(victory_gpu::metal_thread_mac_priority().map(|m| m[0]), Some(mac_base(normal, priority)), "set by another thread to {priority}");
        }
    }

    /// `record_high` as a run has it: a thread at normal that starts
    /// recording runs highest (by halves: above normal in half A, highest in
    /// half B, turned through our handle as the halves' thread does), as
    /// macOS has it too, and reads back normal all along; one the title set
    /// above normal is left, in either half; a thread the title sets itself
    /// is turned no more.
    #[test]
    #[cfg(windows)]
    fn a_recording_thread_runs_highest_and_turns_with_the_halves() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        let name = "a_recording_thread_runs_highest_and_turns_with_the_halves";
        if !mode().high {
            println!("SKIPPED {name}: needs VICTORY_THREAD_PRIORITY=record_high (and VICTORY_METAL_AB=record for the halves)");
            return;
        }
        if mode().fixed {
            println!("SKIPPED {name}: record_fixed's levels are another test's (a_recording_thread_is_fixed_at_41_and_turns_while_it_sleeps)");
            return;
        }
        let by_halves = halves() == Some(NORMAL);
        std::thread::spawn(move || {
            // SAFETY: the pseudo-handle of this thread; plain calls, here and below.
            let me = unsafe { GetCurrentThread() };
            let normal = normal_from(NORMAL, victory_gpu::metal_thread_mac_priority());
            let has = |want: i32, when: &str| {
                // SAFETY: as above.
                assert_eq!((unsafe { real(me) }, host::get_priority(me)), (want, NORMAL), "{name}: {when}");
                if let Some([base, _]) = victory_gpu::metal_thread_mac_priority() {
                    assert_eq!(base, mac_base(normal, want), "{name}: {when}, as macOS has it");
                }
            };
            host::recording(true);
            // (No frame is presented here: by halves the run is in half A.)
            has(if by_halves { ABOVE_NORMAL } else { HIGHEST }, "at its first recording");
            host::recording(false);
            for half_b in [true, false, true] {
                host::turn_listed(half_b);
                has(if by_halves && !half_b { ABOVE_NORMAL } else { HIGHEST }, if half_b { "half B" } else { "half A" });
            }
            assert_ne!(host::set_priority(mode(), me, ABOVE_NORMAL), 0);
            host::turn_listed(true);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (ABOVE_NORMAL, ABOVE_NORMAL), "{name}: the title's own +1 stays");
            // Now it is as the main recording thread: left, or with `record_high_main` lifted at its next look
            // (the first recording or a later one), turned as the others, and read back as the title set it.
            for first in [true, false] {
                host::recording(first);
                for half_b in [true, false, true] {
                    host::turn_listed(half_b);
                    let want = if mode().main && (half_b || !by_halves) { HIGHEST } else { ABOVE_NORMAL };
                    // SAFETY: as above.
                    assert_eq!((unsafe { real(me) }, host::get_priority(me)), (want, ABOVE_NORMAL), "{name}: the main thread, half B {half_b}");
                }
                assert_ne!(host::set_priority(mode(), me, ABOVE_NORMAL), 0);
                // SAFETY: as above.
                assert_eq!(unsafe { real(me) }, ABOVE_NORMAL, "{name}: the title's ask, again");
            }
            // One the title set otherwise is left in every mode.
            assert_ne!(host::set_priority(mode(), me, BELOW_NORMAL), 0);
            host::recording(false);
            host::turn_listed(true);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, BELOW_NORMAL, "{name}: below normal");
        })
        .join()
        .unwrap();
        println!("RAN {name}: by halves {by_halves}, macOS's priority read {}", victory_gpu::metal_thread_mac_priority().is_some());
    }

    /// `record_fixed` is `record_high` with the recording threads at macOS's
    /// 41 and our DirectStorage workers highest; by halves half A is
    /// `record_high`'s 40, not 36; Windows has highest for them in both.
    #[test]
    fn record_fixed_is_record_high_with_the_recording_threads_at_41() {
        let (high, fixed, alone) = (parse(Some("record_high")), parse(Some(" record_fixed ")), parse(Some("record_fixed_alone")));
        assert_eq!(fixed, Mode { fixed: true, reads: true, ..high });
        assert_eq!(alone, Mode { fixed: true, ..high });
        assert_eq!([value_name(fixed), value_name(alone), value_name(high)], ["record_fixed", "record_fixed_alone", "record_high"]);
        assert_eq!([record_level(fixed, false), record_level(fixed, true)], [HIGHEST; 2]);
        let macs = |mode| [record_mac(mode, 31, false), record_mac(mode, 31, true)];
        assert_eq!([macs(fixed), macs(high), macs(parse(Some("record")))], [[40, 41], [36, 40], [31, 36]]);
        assert_eq!([record_mac(fixed, 26, false), record_mac(fixed, 26, true)], [35, 36], "a process started in the background");
        assert_eq!(halves_named(fixed, Some("record")), Some(NORMAL));
        assert_eq!(level_words(fixed, 31, vec![(3, Default::default())]), "; recording threads by half (A 40, B 41): 3 A not read B not read");
    }

    /// `record_fixed` as a run has it: a thread at normal that starts
    /// recording is 10 over normal on macOS (by halves: 9 in half A), turns
    /// while it sleeps, and reads back normal; Wine's server puts it back at
    /// a `SetThreadPriority` that is not the title's, and its next look sets
    /// it again; what the title asks itself is what it has.
    #[test]
    #[cfg(windows)]
    fn a_recording_thread_is_fixed_at_41_and_turns_while_it_sleeps() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real, SetThreadPriority};
        let name = "a_recording_thread_is_fixed_at_41_and_turns_while_it_sleeps";
        if !mode().fixed || victory_gpu::metal_thread_port().is_none() {
            println!("SKIPPED {name}: needs VICTORY_THREAD_PRIORITY=record_fixed (and VICTORY_METAL_AB=record for the halves) and the Metal bridge");
            return;
        }
        let by_halves = halves() == Some(NORMAL);
        // What the thread is told to do, and then what macOS has for it.
        let (tell, told) = std::sync::mpsc::channel::<fn()>();
        let (say, said) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            for what in told {
                what();
                // SAFETY: the pseudo-handle of this thread; plain calls.
                let (has, reads) = unsafe { (real(GetCurrentThread()), host::get_priority(GetCurrentThread())) };
                say.send((victory_gpu::metal_thread_mac_priority().unwrap()[0], has, reads)).unwrap();
            }
        });
        let after = |what: fn()| {
            tell.send(what).unwrap();
            said.recv().unwrap()
        };
        let (normal, ..) = after(|| ());
        let level = move |half_b: bool| normal + if half_b || !by_halves { 10 } else { 9 };
        // (No frame is presented here: by halves the run is in half A.)
        assert_eq!(after(|| host::recording(true)), (level(false), HIGHEST, NORMAL), "{name}: at its first recording");
        // (The halves' own thread sees half A as it starts and turns nothing after.)
        std::thread::sleep(std::time::Duration::from_millis(200));
        for half_b in [true, false, true, false, true] {
            host::turn_listed(half_b);
            assert_eq!(after(|| ()), (level(half_b), HIGHEST, NORMAL), "{name}: turned asleep, half B {half_b}");
            assert_eq!(after(|| host::recording(false)), (level(half_b), HIGHEST, NORMAL), "{name}: a look changes nothing");
        }
        // SAFETY: the pseudo-handle of the thread that calls.
        let undone = after(|| assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), HIGHEST) }, 0));
        assert_eq!(undone, (normal + 9, HIGHEST, NORMAL), "{name}: Wine's server sets its own");
        assert_eq!(after(|| host::recording(false)), (normal + 10, HIGHEST, NORMAL), "{name}: set again at the next look");
        // SAFETY: as above.
        let asked = after(|| assert_ne!(host::set_priority(mode(), unsafe { GetCurrentThread() }, ABOVE_NORMAL), 0));
        assert_eq!(asked, (normal + 5, ABOVE_NORMAL, ABOVE_NORMAL), "{name}: the title's own ask");
        host::turn_listed(true);
        assert_eq!(after(|| host::recording(false)), (normal + 5, ABOVE_NORMAL, ABOVE_NORMAL), "{name}: and it is turned and set no more");
        drop(tell);
        thread.join().unwrap();
        println!("RAN {name}: by halves {by_halves}, normal {normal}");
    }

    /// `record`: a thread at normal that starts recording runs above normal
    /// and reads back normal; one at another priority is left; and what the
    /// title asks later is what the thread has.
    #[test]
    #[cfg(windows)]
    fn a_recording_thread_at_normal_runs_above_normal() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadPriority as real};
        if mode().high {
            println!("SKIPPED a_recording_thread_at_normal_runs_above_normal: with VICTORY_THREAD_PRIORITY=record_high it runs highest (a_recording_thread_runs_highest_and_turns_with_the_halves)");
            return;
        }
        if std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "record") {
            println!("SKIPPED a_recording_thread_at_normal_runs_above_normal: by halves (VICTORY_METAL_AB=record) the frame's half says which");
            return;
        }
        let record = parse(Some("record"));
        std::thread::spawn(move || {
            // SAFETY: the pseudo-handle and number of this thread.
            let (me, id) = unsafe { (GetCurrentThread(), GetCurrentThreadId()) };
            host::recording(true);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (ABOVE_NORMAL, NORMAL));
            host::recording(false);
            assert!(host::record_words("record", vec![(id, None)], &[], &[], &[]).ends_with(&format!("lifted 1: {id} (mac not read)")));
            // The title's own ask undoes it.
            assert_ne!(host::set_priority(record, me, BELOW_NORMAL), 0);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (BELOW_NORMAL, BELOW_NORMAL));
            assert_ne!(host::set_priority(record, me, ABOVE_NORMAL), 0);
            assert_eq!(host::get_priority(me), ABOVE_NORMAL, "the title's own +1 reads back as +1");
        })
        .join()
        .unwrap();
        std::thread::spawn(|| {
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(Mode::default(), me, 2), 0);
            host::recording(true);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (2, 2), "a thread not at normal is left");
        })
        .join()
        .unwrap();
        assert_eq!(
            host::record_words("record", vec![(9, Some([36, 36])), (4, Some([31, 36]))], &[], &[], &[]),
            "VICTORY_THREAD_PRIORITY=record (5 s): recording threads lifted 2: 4 (mac 31/36), 9 (mac 36/36)"
        );
        use host::Part;
        assert_eq!(
            host::record_words(
                "record_all",
                vec![(4, Some([36, 36]))],
                &[(Part::Frame, 7, ABOVE_NORMAL, HIGHEST, Some([40, 40])), (Part::Orderer, 8, IDLE, NORMAL, None)],
                &[("dstorage", 11, Some([36, 36])), ("XMA decoder", 12, Some([36, 36]))],
                &[(Part::Frame, 13, NORMAL)],
            ),
            "VICTORY_THREAD_PRIORITY=record_all (5 s): recording threads lifted 1: 4 (mac 36/36); frame threads lifted 1: 7 (asked 1, given 2, \
             mac 40/40); read orderers lifted 1: 8 (asked -15, given 0, mac not read); ours lifted 2: dstorage 11 (mac 36/36), XMA decoder 12 \
             (mac 36/36); left as the title set them: Frame 13 (asked 0)"
        );
    }

    /// `record_frame` and `record_feed`: a thread the title set above normal
    /// that presents runs highest and reads back above normal, one it set
    /// idle that orders reads runs at normal and reads back idle; each once,
    /// then as the title asks: set otherwise, it has what it is set, and set
    /// back, it is lifted again at its next present or order. A thread at
    /// another priority is left. One of ours is raised.
    #[test]
    #[cfg(windows)]
    fn a_frame_thread_and_an_orderer_are_lifted_from_what_the_title_asked() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        let record = parse(Some("record_all"));
        std::thread::spawn(move || {
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(record, me, ABOVE_NORMAL), 0);
            host::presenting(true);
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (HIGHEST, ABOVE_NORMAL), "the frame thread");
            host::presenting(false);
            assert_eq!(unsafe { real(me) }, HIGHEST);
            // The title sets it otherwise: it has that, and is not lifted again from it.
            assert_ne!(host::set_priority(record, me, NORMAL), 0);
            host::presenting(false);
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (NORMAL, NORMAL), "set by the title");
            // Set back above normal: lifted again at its next present.
            assert_ne!(host::set_priority(record, me, ABOVE_NORMAL), 0);
            host::presenting(false);
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (HIGHEST, ABOVE_NORMAL), "set back and presenting again");
        })
        .join()
        .unwrap();
        std::thread::spawn(move || {
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(record, me, IDLE), 0);
            for _ in 0..3 {
                host::ordering();
            }
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (NORMAL, IDLE), "the orderer");
            assert_ne!(host::set_priority(record, me, ABOVE_NORMAL), 0);
            host::ordering();
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (ABOVE_NORMAL, ABOVE_NORMAL), "set by the title");
        })
        .join()
        .unwrap();
        std::thread::spawn(move || {
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            // At normal: neither a frame thread nor an orderer to lift.
            host::presenting(true);
            host::ordering();
            // SAFETY: as above.
            assert_eq!((unsafe { real(me) }, host::get_priority(me)), (NORMAL, NORMAL), "left");
            host::raise_ours("test", ABOVE_NORMAL);
            assert_eq!(unsafe { real(me) }, ABOVE_NORMAL, "one of ours");
        })
        .join()
        .unwrap();
    }

    /// By halves (`VICTORY_THREAD_PRIORITY=title` with
    /// `VICTORY_METAL_AB=title`, from the shell: both are read once): a
    /// thread the title sets below normal is listed with a handle of ours;
    /// the halves' turn gives it above normal in half B and below normal in
    /// half A, the title reads back below normal in both, and once the title
    /// sets it otherwise the turn leaves it alone.
    #[test]
    #[cfg(windows)]
    fn a_below_normal_thread_turns_with_the_halves() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadPriority as real, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
        let name = "a_below_normal_thread_turns_with_the_halves";
        if halves() != Some(BELOW_NORMAL) {
            println!("SKIPPED {name}: needs VICTORY_THREAD_PRIORITY=title and VICTORY_METAL_AB=title");
            return;
        }
        // The thread's priority as it has it, read from here.
        let has = |id: u32| {
            // SAFETY: a living thread's number (it waits below); the handle is closed once.
            unsafe {
                let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
                assert!(!h.is_null());
                let p = real(h);
                CloseHandle(h);
                p
            }
        };
        let (to_main, from_thread) = std::sync::mpsc::channel::<u32>();
        let (to_thread, from_main) = std::sync::mpsc::channel::<i32>();
        let thread = std::thread::spawn(move || {
            // SAFETY: the pseudo-handle of this thread; plain calls.
            let (me, id) = unsafe { (GetCurrentThread(), GetCurrentThreadId()) };
            while let Ok(ask) = from_main.recv() {
                if ask == i32::MIN {
                    to_main.send(host::get_priority(me) as u32).unwrap();
                } else {
                    assert_ne!(host::set_priority(mode(), me, ask), 0);
                    to_main.send(id).unwrap();
                }
            }
        });
        let ask = |p: i32| {
            to_thread.send(p).unwrap();
            from_thread.recv().unwrap()
        };
        let reads = || ask(i32::MIN) as i32;
        let id = ask(BELOW_NORMAL);
        for half_b in [true, false, true, false] {
            host::turn_listed(half_b);
            let want = if half_b { ABOVE_NORMAL } else { BELOW_NORMAL };
            assert_eq!((has(id), reads()), (want, BELOW_NORMAL), "{name}: half B {half_b}");
        }
        // Set otherwise by the title: no longer turned.
        ask(0);
        host::turn_listed(true);
        assert_eq!((has(id), reads()), (0, 0), "{name}: after the title's own 0");
        drop(to_thread);
        thread.join().unwrap();
    }

    #[test]
    fn only_below_normal_is_lifted() {
        for mode in [parse(Some("title")), parse(Some("title_ds"))] {
            for p in [-15, -2, 0, 1, 2, 15] {
                assert_eq!(given(mode, p), p);
            }
            assert_eq!(given(mode, BELOW_NORMAL), ABOVE_NORMAL);
        }
        assert_eq!(given(Mode::default(), BELOW_NORMAL), BELOW_NORMAL);
    }

    /// A thread the title sets below normal runs above normal, the title
    /// reads back below normal, and a later normal ask is kept as asked.
    #[test]
    #[cfg(windows)]
    fn a_lifted_thread_reads_back_as_asked() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        if std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "title") {
            println!("SKIPPED a_lifted_thread_reads_back_as_asked: by halves (VICTORY_METAL_AB=title) the frame's half says which");
            return;
        }
        std::thread::spawn(|| {
            let title = parse(Some("title"));
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(title, me, BELOW_NORMAL), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, ABOVE_NORMAL);
            assert_eq!(host::get_priority(me), BELOW_NORMAL);
            assert_ne!(host::set_priority(title, me, 0), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, 0);
            assert_eq!(host::get_priority(me), 0);
            // Off: passed on unchanged.
            assert_ne!(host::set_priority(Mode::default(), me, BELOW_NORMAL), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, BELOW_NORMAL);
            assert_eq!(host::get_priority(me), BELOW_NORMAL);
            // A raised worker runs above normal.
            host::raise_current();
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, ABOVE_NORMAL);
        })
        .join()
        .unwrap();
    }
}
