//! macOS port (`VICTORY_PAUSE_WATCH=1`, off by default; log only): the
//! title's pauses of the world, one line each.
//!
//! In a drive the title now and then holds the world still while frames go
//! on being drawn: the car hangs for a second or two, then goes on. The
//! scenario run of 22 December was stopped by one. This watch says when each
//! such pause began, how long it was, and what the title's own words said
//! meanwhile. It reads the title's memory from a thread of its own, every
//! 5 ms, and changes nothing; no thread of the title's runs any code of it.
//! It works in a drive by hand as in a scenario run.
//!
//! (And a fourth, the timer's pace: over half a second the game timer made
//! less than 0.6 of what it was due to, each frame being due its length by
//! the wall clock and 1/15 s at most, the title's own step limit, so that
//! long frames alone are no pause. A run of 22 December crawled at 0.24 and
//! 0.36 of the wall clock for two seconds without the timer ever standing.
//! The line gives the timer's advance, what was due, and the loss.)
//!
//! What counts as a pause (any of the three; a pause lasts until none has
//! held for [`GRACE`], so a request that is set every other frame is one
//! pause, with the number of times it was set):
//!
//! - a flag: the byte of system pauses (+0x7446278; mask 1: requests of
//!   kind 1, mask 2: of kind 2, which the loader of the collision around a
//!   point makes), the user's pause (+0xabbe2e0) or the game's (+0xabbe2e1)
//!   is not 0;
//! - the timer: the title's game timer (+0xabbef40) has not
//!   moved for two frames of the title's frame counter, or for 200 ms;
//! - the place: the player's entity moved at 2 m/s or more and then stood
//!   at exactly the same place for two frames or more while the game timer
//!   went on for 100 ms or more (a car held still under a running clock).
//!
//! The readings are the review's of the image (22 December); what the
//! words mean in the title is its reading, not proved: the line gives the
//! numbers, and a pause by the timer or by the place is caught whether a
//! flag was set or not.
//!
//! A line after each pause of [`SAID`] or more (shorter ones are counted
//! in the summary): when it began (seconds of the watch, the title's frame
//! and game timer), its length, the frames drawn and the timer's advance
//! meanwhile, why (the flags seen, how many times set, the most live
//! requests of each kind, whether the area loader's request was held), the
//! player's place and speed before it, the checked point's distance from
//! the player with the radius and the loader's mask, the title's reads in
//! flight (count and bytes, at the start and the most), the oldest read
//! queue's number, and the slots the area loader wanted that had not the
//! flags 0x180 at the start, with when each got them or left the list. A
//! summary every minute in which there was a pause.
//!
//! Only offsets and short byte patterns of the build are stored here
//! (docs/asset-policy.md).
// (The reading side is for Windows alone; the rest is tested anywhere.)
#![cfg_attr(not(windows), allow(dead_code))]

use std::fmt::Write as _;

/// The switch.
pub const SWITCH: &str = "VICTORY_PAUSE_WATCH";
/// The build the offsets are of (BLAKE3 of the image's file).
const KNOWN: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The title's game timer (ms, a dword), and the instruction that names it,
/// looked at before the watch starts.
const GAME_TIMER: usize = 0x0abb_ef40;
const GAME_TIMER_SITE: (usize, usize, &str) = (
    0x0222_6741,
    7,
    "19f8093700643ae2497193ec0c073c4e462cd4b765779b2c2fc6b668ae455153",
);
/// The byte of system pauses: mask 1 requests of kind 1, mask 2 of kind 2.
const SYSTEM_PAUSE: usize = 0x0744_6278;
/// The live requests of kind 1 and of kind 2 (dwords, counted every frame).
const LIVE_REQUESTS: [usize; 2] = [0x0744_62f0, 0x0744_62f4];
/// The user's pause and the game's (bytes).
const USER_PAUSE: usize = 0x0abb_e2e0;
const GAME_PAUSE: usize = 0x0abb_e2e1;
/// The title's frame counter .
const FRAME_NUMBER: usize = 0x0a94_37ac;
/// The player's entity (pointer; as `pool_watch`'s focus) and an entity's place.
const PLAYER: usize = 0x0ab5_6e38;
const POSITION: usize = 0x70;
/// The area loader of the collision store (at +0xaad3e50): its request's
/// handle (qword, not 0 while held), the radius (float), the mask (word, 0:
/// off), the flags by slot (pointer to words), the slots wanted this frame
/// (count, pointer to dwords; the slot is the low 22 bits, all set: none).
const AREA_HANDLE: usize = 0x0aad_3fb0;
const AREA_RADIUS: usize = 0x0aad_3f64;
const AREA_MASK: usize = 0x0aad_3f5a;
const SLOT_FLAGS: usize = 0x0aad_3e68;
const WANTED_COUNT: usize = 0x0aad_3edc;
const WANTED_LIST: usize = 0x0aad_3ee0;
const NO_SLOT: u32 = 0x3f_ffff;
/// The flags a wanted slot has when the loader asks no more of it.
const SLOT_HAS: u16 = 0x180;
/// The most slots read from the wanted list (the count is another thread's).
const WANTED_MOST: u32 = 4096;
/// The point the loader checks around (four floats).
const CHECK_POINT: usize = 0x0745_5b40;
/// The title's reads in flight (dword), their bytes (qword), and the number
/// of the oldest read queue (byte, 0xff: none).
const READS: usize = 0x078f_6968;
const READ_BYTES: usize = 0x078f_6970;
const OLDEST_QUEUE: usize = 0x09c3_e0be;
/// The title's lock around its reservation of reads: a qword whose high 32
/// bits are the owner's number as the title keeps it (all set: free), and
/// the depth (dword). In the pauses of 22 December the count of reads in
/// flight stood still from start to end: one thread held this lock
/// throughout. Who, and where it stood, is what the watch is after.
const READ_LOCK: usize = 0x078f_6940;
const READ_LOCK_DEPTH: usize = 0x078f_6950;
const NO_OWNER: u32 = u32::MAX;
/// The owner's stack is looked at this many times a pause at most, this far
/// apart (s), and not before the pause is this old (short ones are let be).
const SHOTS: usize = 16;
const SHOTS_APART: f64 = 0.1;

/// The period of the watch's look (ms).
const PERIOD_MS: u64 = 5;
/// A pause ends when nothing has said "paused" for this long (s).
const GRACE: f64 = 0.15;
/// The window (s) over which the game timer's pace is judged, and the part
/// of what was due below which it is a pause.
const WINDOW: f64 = 0.5;
const SLOW: f64 = 0.6;
/// A pause of this length (s) or more gets a line.
const SAID: f64 = 0.05;
/// The slots named in a line, at most.
const NAMED: usize = 24;

/// The pause open now in which a system pause of kind 2 was seen: the number
/// it will have if it is said (0: none, or the watch is off). For another
/// part's line (`VICTORY_XMEM_STATS`), to count what falls in such a pause.
static KIND2: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn kind2() -> u32 {
    KIND2.load(std::sync::atomic::Ordering::Relaxed)
}

/// That pause, or the last one: its number, when it began, and when it ended
/// (`None`: it is on). For the same line, which cuts a call's time at the
/// pause's ends.
static KIND2_SPAN: std::sync::Mutex<Option<(u32, std::time::Instant, Option<std::time::Instant>)>> =
    std::sync::Mutex::new(None);

pub fn kind2_span() -> Option<(u32, std::time::Instant, Option<std::time::Instant>)> {
    *KIND2_SPAN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the switch's value asks for the watch.
pub fn wanted(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// What the watch reads at one look.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
    /// Seconds from the watch's start.
    wall: f64,
    frame: u32,
    /// The title's game timer (ms).
    timer: u32,
    system: u8,
    user: u8,
    game: u8,
    live: [u32; 2],
    /// The area loader's request is held.
    area: bool,
    radius: f32,
    mask: u16,
    check: [f32; 4],
    /// The player's place (m), `None` without a player.
    place: Option<[f32; 3]>,
    reads: u32,
    read_bytes: u64,
    oldest_queue: u8,
    /// The read lock's owner ([`NO_OWNER`]: free) and depth.
    owner: u32,
    depth: u32,
    /// The slots the area loader wants, with their flags; read only while a
    /// flag is set or a pause is open.
    slots: Vec<(u32, u16)>,
}

impl Sample {
    fn flagged(&self) -> bool {
        self.system != 0 || self.user != 0 || self.game != 0
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
}

/// A pause that is open.
#[derive(Debug)]
struct Pause {
    began: f64,
    /// The last look at which something said "paused".
    last: f64,
    frame: u32,
    last_frame: u32,
    timer: u32,
    last_timer: u32,
    /// What the timer was due to have advanced (ms), at the start and at the end.
    due: (f64, f64),
    by_slow: bool,
    /// The flags seen (or-ed), and how many times they went from 0 to set.
    system: u8,
    user: u8,
    game: u8,
    sets: u32,
    by_timer: bool,
    by_place: bool,
    live_most: [u32; 2],
    /// Looks with a flag set, and of them with the area loader's request held.
    looks: (u32, u32),
    place: Option<[f32; 3]>,
    /// The player's speed before it (m/s).
    speed: f32,
    check: [f32; 4],
    radius: f32,
    mask: u16,
    reads: (u32, u32),
    read_bytes: (u64, u64),
    oldest_queue: u8,
    /// The wanted slots without the flags at the first look that read them.
    lacking: Option<Vec<(u32, u16)>>,
    /// Who held the title's read lock at the looks with a system pause of
    /// kind 2 set (the owner, how many looks, the ms since the look before
    /// each summed), and the most depth.
    owners: Vec<(u32, u32, f32)>,
    depth_most: u32,
    /// Of those, the ones that got the flags (`true`) or left the list, and when (ms into the pause).
    settled: Vec<(u32, bool, f64)>,
}

/// The watch's state between looks.
#[derive(Default)]
struct Tracker {
    before: Option<Sample>,
    /// When the timer last moved, and the frames since.
    timer_moved: f64,
    timer_frames: u32,
    /// When the place last changed, the frames since, the timer then, and the speed of that last move (m/s).
    place_moved: f64,
    place_frames: u32,
    place_timer: u32,
    step_speed: f32,
    /// What the game timer was due to advance so far (ms): each frame's
    /// length by the wall clock, 1/15 s at most (the title's own step
    /// limit: behind long frames the timer falls back without any pause).
    due: f64,
    /// When the last frame began, and `due` when the timer last moved.
    frame_at: f64,
    timer_moved_due: f64,
    /// The frames of the last [`WINDOW`]: when each began, its number, the timer and `due` then.
    frames: std::collections::VecDeque<(f64, u32, u32, f64)>,
    pause: Option<Pause>,
    /// Pauses said: how many, their seconds, the longest (s).
    said: (u32, f64, f64),
    /// Pauses shorter than [`SAID`]: how many, their seconds.
    short: (u32, f64),
    /// The pause last said: when it began and ended (for the threads' line).
    ended: Option<(f64, f64)>,
}

/// How far apart the threads' processor times are read (s), and how many
/// threads a line names.
const THREADS_EVERY: f64 = 0.25;
const THREADS_NAMED: usize = 14;
/// The title's idle priority (`THREAD_PRIORITY_IDLE`).
const IDLE: i32 = -15;

/// The line of a pause's threads: `rows` are each thread's number, its
/// priority and the processor time (100 ns) it got between the two readings
/// around the pause, `window` s apart; `pause` s of that was the pause.
///
/// Is the pause a thread of the title's going hungry? A thread that got
/// about the whole window was running all the time; threads the title set
/// to idle (-15) that got next to nothing while others ran are the ones to
/// look at. What a thread waited for, and how long it stood ready without a
/// core, the system does not say through this interface.
fn threads_line(number: u32, pause: f64, window: f64, mut rows: Vec<(u32, i32, u64)>) -> String {
    let ms = |cpu: u64| cpu as f64 / 1e4;
    rows.sort_by_key(|&(thread, _, cpu)| (std::cmp::Reverse(cpu), thread));
    let all: u64 = rows.iter().map(|r| r.2).sum();
    let idle: Vec<&(u32, i32, u64)> = rows.iter().filter(|r| r.1 == IDLE).collect();
    let named = |rows: &mut dyn Iterator<Item = &(u32, i32, u64)>| {
        rows.take(THREADS_NAMED)
            .map(|&(thread, priority, cpu)| format!("{thread} p{priority} {:.0} ms", ms(cpu)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "pause watch: pause {number} threads: processor time over {:.0} ms around the pause of {:.0} ms ({} threads, {:.0} ms in all, {:.2} cores); the most: {}; at priority {IDLE}: {} threads, {:.0} ms in all: {}",
        window * 1e3,
        pause * 1e3,
        rows.len(),
        ms(all),
        ms(all) / (window * 1e3).max(1.),
        named(&mut rows.iter().filter(|r| r.2 != 0)),
        idle.len(),
        ms(idle.iter().map(|r| r.2).sum()),
        named(&mut idle.iter().copied())
    )
}

impl Tracker {
    /// Whether the slots are to be read at the next look.
    fn wants_slots(&self) -> bool {
        self.pause.is_some()
    }

    /// One look; the line of a pause that ended, if it is long enough to say.
    fn look(&mut self, now: &Sample) -> Option<String> {
        let Some(before) = self.before.replace(now.clone()) else {
            (self.timer_moved, self.place_moved, self.place_timer) =
                (now.wall, now.wall, now.timer);
            self.frame_at = now.wall;
            return None;
        };
        let new_frame = now.frame != before.frame;
        let due_before = self.due;
        if new_frame {
            self.due += (now.wall - self.frame_at).min(1. / 15.) * 1e3;
            self.frame_at = now.wall;
            self.frames
                .push_back((now.wall, now.frame, now.timer, self.due));
            while self.frames.len() > 2 && now.wall - self.frames[1].0 >= WINDOW {
                self.frames.pop_front();
            }
        }
        // The timer goes slower than it is due to: over the window it made
        // less than `SLOW` of what was due, and so did the last frame (so a
        // pause's end is not smeared over the window after it). It began at
        // the first frame of the window that was that slow.
        let slow_step = |a: &(f64, u32, u32, f64), b: &(f64, u32, u32, f64)| {
            f64::from(b.2.wrapping_sub(a.2)) < SLOW * (b.3 - a.3)
        };
        let by_slow = match (self.frames.front(), self.frames.back()) {
            (Some(first), Some(last))
                if self.frames.len() >= 4
                    && last.0 - first.0 >= WINDOW
                    && slow_step(first, last) =>
            {
                let n = self.frames.len();
                slow_step(&self.frames[n - 2], last)
                    .then(|| {
                        (0..n - 1)
                            .find(|&i| slow_step(&self.frames[i], &self.frames[i + 1]))
                            .map(|i| self.frames[i])
                    })
                    .flatten()
            }
            _ => None,
        };
        if now.timer != before.timer {
            (self.timer_moved, self.timer_frames, self.timer_moved_due) = (now.wall, 0, self.due);
        } else if new_frame {
            self.timer_frames += 1;
        }
        match (now.place, before.place) {
            (Some(here), Some(there)) if here == there => self.place_frames += u32::from(new_frame),
            (Some(here), Some(there)) => {
                let took = (now.wall - self.place_moved).max(1e-3) as f32;
                self.step_speed = distance(here, there) / took;
                (self.place_moved, self.place_frames, self.place_timer) = (now.wall, 0, now.timer);
            }
            _ => {
                self.step_speed = 0.;
                (self.place_moved, self.place_frames, self.place_timer) = (now.wall, 0, now.timer);
            }
        }
        let flagged = now.flagged();
        let by_timer = now.timer == before.timer
            && (self.timer_frames >= 2 || now.wall - self.timer_moved >= 0.2);
        let by_place = self.place_frames >= 2
            && self.step_speed >= 2.
            && now.timer.wrapping_sub(self.place_timer) >= 100;
        if flagged || by_timer || by_place || by_slow.is_some() {
            // (A pause by the timer or the place began when that last moved;
            // each with the frame, the timer and what was due then.)
            let (began, frame, timer, due) = [
                (
                    flagged,
                    (before.wall, before.frame, before.timer, due_before),
                ),
                (
                    by_timer,
                    (
                        self.timer_moved,
                        before.frame,
                        before.timer,
                        self.timer_moved_due,
                    ),
                ),
                (
                    by_place,
                    (self.place_moved, before.frame, before.timer, due_before),
                ),
                (by_slow.is_some(), by_slow.unwrap_or_default()),
            ]
            .iter()
            .filter(|(yes, _)| *yes)
            .map(|(_, from)| *from)
            .fold(
                (now.wall, before.frame, before.timer, due_before),
                |a, b| if b.0 < a.0 { b } else { a },
            );
            let speed = self.step_speed;
            let pause = self.pause.get_or_insert_with(|| Pause {
                began,
                last: now.wall,
                frame,
                last_frame: now.frame,
                timer,
                last_timer: now.timer,
                due: (due, due),
                by_slow: false,
                system: 0,
                user: 0,
                game: 0,
                sets: 0,
                by_timer: false,
                by_place: false,
                live_most: [0; 2],
                looks: (0, 0),
                place: before.place,
                speed,
                check: now.check,
                radius: now.radius,
                mask: now.mask,
                reads: (now.reads, now.reads),
                read_bytes: (now.read_bytes, now.read_bytes),
                oldest_queue: now.oldest_queue,
                lacking: None,
                owners: Vec::new(),
                depth_most: 0,
                settled: Vec::new(),
            });
            pause.began = pause.began.min(began);
            (pause.last, pause.last_frame, pause.last_timer) = (now.wall, now.frame, now.timer);
            pause.due.1 = self.due;
            pause.by_slow |= by_slow.is_some();
            pause.system |= now.system;
            pause.user |= now.user;
            pause.game |= now.game;
            pause.sets += u32::from(flagged && !before.flagged());
            pause.by_timer |= by_timer;
            pause.by_place |= by_place;
            if now.system & 2 != 0 {
                // (With the time since the look before: the looks are not evenly apart.)
                let since = ((now.wall - before.wall) * 1e3) as f32;
                match pause
                    .owners
                    .iter()
                    .position(|(owner, _, _)| *owner == now.owner)
                {
                    Some(i) => {
                        (pause.owners[i].1, pause.owners[i].2) =
                            (pause.owners[i].1 + 1, pause.owners[i].2 + since)
                    }
                    None if pause.owners.len() < 8 => pause.owners.push((now.owner, 1, since)),
                    None => {}
                }
                pause.depth_most = pause.depth_most.max(now.depth);
            }
            if flagged {
                pause.looks = (pause.looks.0 + 1, pause.looks.1 + u32::from(now.area));
                pause.live_most = [
                    pause.live_most[0].max(now.live[0]),
                    pause.live_most[1].max(now.live[1]),
                ];
            }
        }
        let pause = self.pause.as_mut()?;
        pause.reads.1 = pause.reads.1.max(now.reads);
        pause.read_bytes.1 = pause.read_bytes.1.max(now.read_bytes);
        let at = (now.wall - pause.began) * 1e3;
        let settled = &mut pause.settled;
        if let Some(lacking) = &mut pause.lacking {
            lacking.retain(
                |&(slot, _)| match now.slots.iter().find(|(s, _)| *s == slot) {
                    Some((_, flags)) if flags & SLOT_HAS != SLOT_HAS => true,
                    found => {
                        settled.push((slot, found.is_some(), at));
                        false
                    }
                },
            );
        } else if !now.slots.is_empty() {
            pause.lacking = Some(
                now.slots
                    .iter()
                    .copied()
                    .filter(|(_, flags)| flags & SLOT_HAS != SLOT_HAS)
                    .collect(),
            );
        }
        if now.wall - pause.last < GRACE {
            return None;
        }
        let pause = self.pause.take()?;
        let length = pause.last - pause.began;
        if length < SAID {
            self.short = (self.short.0 + 1, self.short.1 + length);
            return None;
        }
        self.said = (
            self.said.0 + 1,
            self.said.1 + length,
            self.said.2.max(length),
        );
        self.ended = Some((pause.began, pause.last));
        Some(pause.line(self.said.0))
    }

    /// The summary so far.
    fn summary(&self) -> String {
        format!(
            "pause watch: so far {} pauses, {:.2} s in all, the longest {:.0} ms; shorter than {:.0} ms and not said: {} ({:.2} s)",
            self.said.0,
            self.said.1,
            self.said.2 * 1e3,
            SAID * 1e3,
            self.short.0,
            self.short.1
        )
    }
}

impl Pause {
    fn line(&self, number: u32) -> String {
        let (went, due) = (
            self.last_timer.wrapping_sub(self.timer),
            self.due.1 - self.due.0,
        );
        let mut text = format!(
            "pause watch: pause {number} began {:.3} s (frame {}, game timer {} ms), {:.0} ms long, {} frames drawn, the game timer +{went} ms of {due:.0} ms due ({:.0} ms lost); why:",
            self.began,
            self.frame,
            self.timer,
            (self.last - self.began) * 1e3,
            self.last_frame.wrapping_sub(self.frame),
            due - f64::from(went)
        );
        let mut why = Vec::new();
        if self.system != 0 || self.user != 0 || self.game != 0 {
            why.push(format!(
                "flags (system {:#x}, user {}, game {}; set {} times; live requests at most kind 1: {}, kind 2: {}; the area loader's request held at {} of {} looks)",
                self.system, self.user, self.game, self.sets, self.live_most[0], self.live_most[1], self.looks.1, self.looks.0
            ));
        }
        if self.by_timer {
            why.push("the game timer stood".into());
        }
        if self.by_slow {
            why.push(format!(
                "the game timer went slower than {SLOW} of what was due"
            ));
        }
        if self.by_place {
            why.push("the place stood while the game timer went".into());
        }
        text.push(' ');
        text.push_str(&why.join("; "));
        match self.place {
            Some(place) => {
                let _ = write!(
                    text,
                    "; the player at {:.2},{:.2} km z {:.1} m, {:.1} km/h before; the checked point {:?} is {:.1} m from the player",
                    place[0] / 1000.,
                    place[1] / 1000.,
                    place[2],
                    self.speed * 3.6,
                    self.check,
                    distance(place, [self.check[0], self.check[1], self.check[2]])
                );
            }
            None => {
                let _ = write!(text, "; no player; the checked point {:?}", self.check);
            }
        }
        let _ = write!(
            text,
            ", radius {:.1}, mask {:#x}; reads in flight {} at the start, {} at most (bytes {} and {}), the oldest queue {}",
            self.radius,
            self.mask,
            self.reads.0,
            self.reads.1,
            self.read_bytes.0,
            self.read_bytes.1,
            self.oldest_queue
        );
        if !self.owners.is_empty() {
            let held = self
                .owners
                .iter()
                .map(|&(owner, looks, ms)| {
                    if owner == NO_OWNER {
                        format!("nobody at {looks} looks ({ms:.0} ms)")
                    } else {
                        format!("thread {owner} at {looks} looks ({ms:.0} ms)")
                    }
                })
                .collect::<Vec<_>>();
            let _ = write!(
                text,
                "; the title's read lock, at the looks with a pause of kind 2: {} (depth {} at most)",
                held.join(", "),
                self.depth_most
            );
        }
        match &self.lacking {
            None => text.push_str("; wanted slots: none read"),
            Some(still) => {
                let all = still.len() + self.settled.len();
                let _ = write!(
                    text,
                    "; wanted slots without flags 0x180 at the start: {all}"
                );
                if !self.settled.is_empty() {
                    let named = self
                        .settled
                        .iter()
                        .take(NAMED)
                        .map(|(slot, got, at)| {
                            format!("{slot}@{at:.0}{}", if *got { "" } else { " left" })
                        })
                        .collect::<Vec<_>>();
                    let _ = write!(
                        text,
                        "; got them or left the list (slot@ms): {}",
                        named.join(", ")
                    );
                    if self.settled.len() > NAMED {
                        let _ = write!(text, " and {} more", self.settled.len() - NAMED);
                    }
                }
                if !still.is_empty() {
                    let named = still
                        .iter()
                        .take(NAMED)
                        .map(|(slot, flags)| format!("{slot}:{flags:#x}"))
                        .collect::<Vec<_>>();
                    let _ = write!(
                        text,
                        "; still without at the end (slot:flags): {}",
                        named.join(", ")
                    );
                    if still.len() > NAMED {
                        let _ = write!(text, " and {} more", still.len() - NAMED);
                    }
                }
            }
        }
        text
    }
}

/// An entity's place in metres from its 16 position bytes (`pool_watch`).
fn place_of(position: &[u8; 16]) -> Option<[f32; 3]> {
    let float = |at: usize| f32::from_le_bytes(position[at..at + 4].try_into().unwrap());
    let word = |at: usize| f32::from(i16::from_le_bytes(position[at..at + 2].try_into().unwrap()));
    let place = [
        float(0) + 32. * word(12),
        float(4) + 32. * word(14),
        float(8),
    ];
    place
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 16_000.)
        .then_some(place)
}

#[cfg(windows)]
fn sample(
    reader: &mut crate::pool_watch::Reader,
    base: usize,
    wall: f64,
    slots: bool,
) -> Option<Sample> {
    let byte = |reader: &mut crate::pool_watch::Reader, at: usize| {
        reader.bytes::<1>(base + at).map(|b| b[0])
    };
    let float = |reader: &mut crate::pool_watch::Reader, at: usize| {
        reader.bytes::<4>(base + at).map(f32::from_le_bytes)
    };
    let mut now = Sample {
        wall,
        frame: reader.dword(base + FRAME_NUMBER)?,
        timer: reader.dword(base + GAME_TIMER)?,
        system: byte(reader, SYSTEM_PAUSE)?,
        user: byte(reader, USER_PAUSE)?,
        game: byte(reader, GAME_PAUSE)?,
        live: [
            reader.dword(base + LIVE_REQUESTS[0])?,
            reader.dword(base + LIVE_REQUESTS[1])?,
        ],
        area: reader.pointer(base + AREA_HANDLE)? != 0,
        radius: float(reader, AREA_RADIUS)?,
        mask: u16::from_le_bytes(reader.bytes::<2>(base + AREA_MASK)?),
        check: std::array::from_fn(|i| float(reader, CHECK_POINT + 4 * i).unwrap_or(f32::NAN)),
        place: reader
            .pointer(base + PLAYER)
            .and_then(|entity| reader.bytes::<16>(entity + POSITION))
            .as_ref()
            .and_then(place_of),
        reads: reader.dword(base + READS)?,
        read_bytes: reader.pointer(base + READ_BYTES)? as u64,
        oldest_queue: byte(reader, OLDEST_QUEUE)?,
        owner: (reader.pointer(base + READ_LOCK)? as u64 >> 32) as u32,
        depth: reader.dword(base + READ_LOCK_DEPTH)?,
        slots: Vec::new(),
    };
    if slots || now.flagged() {
        // (The list is the title's thread's: the count and both pointers are
        // looked at before anything is read through them, and what comes of
        // it goes into a log line alone.)
        let count = reader.dword(base + WANTED_COUNT)?.min(WANTED_MOST) as usize;
        if let (Some(list), Some(flags)) = (
            reader.pointer(base + WANTED_LIST),
            reader.pointer(base + SLOT_FLAGS),
        ) {
            for i in 0..count {
                let Some(slot) = reader.dword(list + 4 * i).map(|v| v & NO_SLOT) else {
                    break;
                };
                if slot == NO_SLOT {
                    continue;
                }
                if let Some(word) = reader.bytes::<2>(flags + 2 * slot as usize) {
                    now.slots.push((slot, u16::from_le_bytes(word)));
                }
            }
        }
    }
    Some(now)
}

/// Where a thread of this process stands: it is stopped, its registers are
/// read and its stack walked into a buffer made before the stop, and it is
/// let go: at every way out after the stop. Nothing between the stop and
/// the letting go allocates, logs or takes a lock the thread could hold
/// (but the unwinder's own). As `stacks::frames_of` (a debugging build's),
/// which is tested there.
#[cfg(windows)]
pub(crate) fn stopped_frames(thread: usize) -> Vec<u64> {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_FULL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};
    /// `THREAD_BASIC_INFORMATION`.
    #[repr(C)]
    struct BasicInfo {
        exit_status: i32,
        teb: *const usize,
        client_id: [usize; 2],
        affinity: usize,
        priority: i32,
        base_priority: i32,
    }
    let thread = thread as windows_sys::Win32::Foundation::HANDLE;
    let mut frames = Vec::with_capacity(crate::crash::MAX_FRAMES);
    let mut info = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = crate::crash::Aligned16(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: a thread of this process that is not this one; stopped first
    // (a running thread may end and free its TEB between the query and the
    // read), and let go at every way out below.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return frames;
        }
        let status = NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        );
        if status == 0 && !info.teb.is_null() {
            // (The TEB's NT_TIB holds the stack's base at +8 and its limit at +0x10.)
            let (high, low) = (info.teb.add(1).read(), info.teb.add(2).read());
            if GetThreadContext(thread, &mut context.0) != 0 {
                crate::crash::unwind_into(context.0, low, high, &mut frames);
            }
        }
        ResumeThread(thread);
    }
    frames
}

/// The process's threads, with a handle to each for its times.
#[cfg(windows)]
#[derive(Default)]
pub(crate) struct Threads {
    handles: std::collections::HashMap<u32, usize>,
    /// Handles with the right to stop a thread and read its registers.
    stops: std::collections::HashMap<u32, usize>,
}

#[cfg(windows)]
impl Threads {
    /// A handle to stop the thread numbered `thread` by, if that is a
    /// thread of this process the list knows, and not the watch's own.
    pub(crate) fn to_stop(&mut self, thread: u32) -> Option<usize> {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThreadId, OpenThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
            THREAD_SUSPEND_RESUME,
        };
        // SAFETY: plain calls; a thread's number of this process, null if refused.
        unsafe {
            if !self.handles.contains_key(&thread) || thread == GetCurrentThreadId() {
                return None;
            }
            let handle = *self.stops.entry(thread).or_insert_with(|| {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                    0,
                    thread,
                ) as usize
            });
            (handle != 0).then_some(handle)
        }
    }

    /// Looks for threads not known yet.
    pub(crate) fn list(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: plain calls; the entry is ours, with its size set; the snapshot is closed.
        unsafe {
            let (process, snapshot) = (
                GetCurrentProcessId(),
                CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
            );
            if snapshot == INVALID_HANDLE_VALUE {
                return;
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == process
                    && !self.handles.contains_key(&entry.th32ThreadID)
                {
                    let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID)
                        as usize;
                    if handle != 0 {
                        self.handles.insert(entry.th32ThreadID, handle);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
    }

    /// Each thread's priority and processor time so far (100 ns); a thread
    /// that has ended is forgotten.
    pub(crate) fn times(&mut self) -> std::collections::HashMap<u32, (i32, u64)> {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
        use windows_sys::Win32::System::Threading::{GetThreadPriority, GetThreadTimes};
        let mut times = std::collections::HashMap::new();
        self.handles.retain(|&thread, &mut handle| {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
            let whole =
                |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
            // SAFETY: a handle of ours to a thread, and four words of ours.
            let ok = unsafe {
                GetThreadTimes(handle as _, &mut made, &mut ended, &mut kernel, &mut user)
            } != 0;
            if ok && whole(ended) == 0 {
                // SAFETY: as above.
                times.insert(
                    thread,
                    (
                        unsafe { GetThreadPriority(handle as _) },
                        whole(kernel) + whole(user),
                    ),
                );
                true
            } else {
                // SAFETY: our handle, closed once.
                unsafe { CloseHandle(handle as _) };
                false
            }
        });
        times
    }
}

/// The switch at the title's start: the line to print, `None` when the
/// switch does not ask for the watch. `build`: the BLAKE3 of the image's
/// file; the image is mapped at `base`, `size` bytes of it.
#[cfg(windows)]
pub fn at_start(value: Option<&str>, build: &str, base: usize, size: u32) -> Option<String> {
    if !wanted(value) {
        return value
            .filter(|v| !matches!(v.trim(), "" | "0"))
            .map(|v| format!("{SWITCH}={v}: unknown (1): off"));
    }
    let (site, len, expected) = GAME_TIMER_SITE;
    // SAFETY: the image is mapped, and the site is inside it (looked at first).
    let timer = build.eq_ignore_ascii_case(KNOWN)
        && size as usize >= USER_PAUSE + 0x1000
        && blake3::hash(unsafe { std::slice::from_raw_parts((base + site) as *const u8, len) })
            .to_hex()
            .as_str()
            == expected;
    if !timer {
        return Some(format!(
            "{SWITCH}=1: not started: its addresses are of another build of the title"
        ));
    }
    let started = std::thread::Builder::new().name("victory pause watch".into()).spawn(move || {
        let mut reader = crate::pool_watch::Reader::default();
        let mut tracker = Tracker::default();
        let start = std::time::Instant::now();
        let (mut forgot, mut summed, mut told) = (0u64, 0u64, (0u32, 0u32));
        let mut threads = Threads::default();
        let mut readings: std::collections::VecDeque<(f64, std::collections::HashMap<u32, (i32, u64)>)> = Default::default();
        let (mut pending, mut listed): (Vec<(u32, f64, f64)>, f64) = (Vec::new(), 0.);
        let mut shots: Vec<(f64, u32, Vec<u64>)> = Vec::with_capacity(SHOTS);
        let (mut shot_at, mut unknown, mut stood) = (0f64, None::<u32>, std::time::Duration::ZERO);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(PERIOD_MS));
            let wall = start.elapsed();
            if wall.as_secs() != forgot {
                forgot = wall.as_secs();
                reader.forget();
            }
            let Some(now) = sample(&mut reader, base, wall.as_secs_f64(), tracker.wants_slots()) else { continue };
            let at = wall.as_secs_f64();
            let said = tracker.look(&now);
            if let Some(line) = &said {
                tracing::info!("{line}");
                if let Some((began, ended)) = tracker.ended.take() {
                    pending.push((tracker.said.0, began, ended));
                }
                // The looks at the read lock owner's stack, said now (the
                // thread runs; naming an address may take a lock).
                let number = tracker.said.0;
                for (ms, owner, frames) in shots.drain(..) {
                    let places = frames.iter().map(|&pc| crate::crash::locate(pc as usize)).collect::<Vec<_>>();
                    tracing::info!("pause watch: pause {number} read lock owner: thread {owner} at +{ms:.0} ms: {}", places.join(" < "));
                }
                if let Some(owner) = unknown.take() {
                    tracing::info!("pause watch: pause {number} read lock owner: {owner} is not the number of a thread of this process as the system has them: its stack was not looked at");
                }
                if !stood.is_zero() {
                    tracing::info!("pause watch: pause {number} read lock owner: the looks at its stack stopped it for {:.2} ms in all", stood.as_secs_f64() * 1e3);
                    stood = std::time::Duration::ZERO;
                }
            }
            let kind2 = tracker.pause.as_ref().is_some_and(|pause| pause.system & 2 != 0);
            KIND2.store(if kind2 { tracker.said.0 + 1 } else { 0 }, std::sync::atomic::Ordering::Relaxed);
            {
                let seconds = |s: f64| start + std::time::Duration::from_secs_f64(s.max(0.));
                let mut span = KIND2_SPAN.lock().unwrap_or_else(|e| e.into_inner());
                match tracker.pause.as_ref().filter(|pause| pause.system & 2 != 0) {
                    Some(pause) => *span = Some((tracker.said.0 + 1, seconds(pause.began), None)),
                    // (Over: it ended at the last look that said "paused", the grace before now.)
                    None => {
                        if let Some((_, _, ended @ None)) = span.as_mut() {
                            *ended = Some(seconds(at - GRACE));
                        }
                    }
                }
            }
            if said.is_none() && tracker.pause.is_none() {
                // (A pause too short to say: its looks go with it.)
                shots.clear();
                (unknown, stood) = (None, std::time::Duration::ZERO);
            }
            // Where the owner of the title's read lock stands: in a pause
            // with a system pause of kind 2, not in its first tenth of a
            // second, a few looks at that thread's stack. The thread is
            // stopped only while its registers are read and its stack
            // walked into a buffer made beforehand (`stacks::frames_of`);
            // nothing is said or allocated meanwhile.
            if let Some(began) = tracker.pause.as_ref().map(|pause| pause.began) {
                let due = shots.len() < SHOTS && at - began >= SHOTS_APART && at - shot_at >= SHOTS_APART;
                if due && now.system & 2 != 0 && now.owner != NO_OWNER {
                    shot_at = at;
                    match threads.to_stop(now.owner) {
                        Some(handle) => {
                            let before = std::time::Instant::now();
                            let frames = stopped_frames(handle);
                            stood += before.elapsed();
                            shots.push(((at - began) * 1e3, now.owner, frames));
                        }
                        None => unknown = Some(now.owner),
                    }
                }
            }
            // The threads' processor times, four times a second (the list
            // of threads looked at again every 5 s); a pause's line once
            // there is a reading after its end.
            if readings.back().is_none_or(|(then, _)| at - then >= THREADS_EVERY) {
                if at - listed >= 5. || readings.is_empty() {
                    listed = at;
                    threads.list();
                }
                readings.push_back((at, threads.times()));
                if readings.len() > 64 {
                    readings.pop_front();
                }
                let (_, after) = readings.back().expect("just pushed");
                pending.retain(|&(number, began, ended)| {
                    if ended > at {
                        return true;
                    }
                    let (from, before) = readings.iter().rev().find(|(then, _)| *then <= began).unwrap_or(&readings[0]);
                    let rows = after
                        .iter()
                        .map(|(&thread, &(priority, cpu))| (thread, priority, cpu.saturating_sub(before.get(&thread).map_or(0, |b| b.1))))
                        .collect();
                    tracing::info!("{}", threads_line(number, ended - began, at - from, rows));
                    false
                });
            }
            if wall.as_secs() / 60 != summed {
                summed = wall.as_secs() / 60;
                if told != (tracker.said.0, tracker.short.0) {
                    told = (tracker.said.0, tracker.short.0);
                    tracing::info!("{}", tracker.summary());
                }
            }
        }
    });
    Some(match started {
        Ok(_) => format!(
            "{SWITCH}=1: on: the title's pause flags, game timer and the player's place are read every {PERIOD_MS} ms from a thread of the watch's own; a line after each pause of {:.0} ms or more, a summary every minute with one; nothing is changed",
            SAID * 1e3
        ),
        Err(_) => format!("{SWITCH}=1: not started: its thread did not start"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks every 5 ms from `from` to `to` (ms), a frame every 65 ms, with
    /// `each` setting what the title's words say at the look.
    fn run(
        tracker: &mut Tracker,
        from: u32,
        to: u32,
        mut each: impl FnMut(u32, &mut Sample),
    ) -> Vec<String> {
        (from..to)
            .step_by(5)
            .filter_map(|ms| {
                let mut now = Sample {
                    wall: f64::from(ms) / 1e3,
                    frame: ms / 65,
                    oldest_queue: 0xff,
                    ..Sample::default()
                };
                each(ms, &mut now);
                tracker.look(&now)
            })
            .collect()
    }

    #[test]
    fn the_switch_is_on_for_one_alone() {
        assert!(wanted(Some("1")) && wanted(Some(" 1 ")));
        assert!(!wanted(None) && !wanted(Some("")) && !wanted(Some("0")) && !wanted(Some("log")));
    }

    /// A drive with no pause says nothing; the timer steps once a frame.
    #[test]
    fn a_drive_without_a_pause_says_nothing() {
        let mut tracker = Tracker::default();
        let lines = run(&mut tracker, 0, 3_000, |ms, now| {
            now.timer = ms / 65 * 65;
            now.place = Some([ms as f32 / 65. * 2., 0., 10.]);
        });
        assert!(lines.is_empty(), "{lines:?}");
        assert_eq!((tracker.said.0, tracker.short.0), (0, 0));
    }

    /// A request of kind 2 set every other frame for a second, the timer
    /// standing with it: one pause, with the times it was set, the slots
    /// that had not the flags and when one got them.
    #[test]
    fn a_request_set_every_other_frame_is_one_pause() {
        let mut tracker = Tracker::default();
        let lines = run(&mut tracker, 0, 3_000, |ms, now| {
            let paused = (1_000..2_000).contains(&ms);
            now.timer = if paused {
                975
            } else if ms < 1_000 {
                ms / 65 * 65
            } else {
                975 + (ms - 2_000) / 65 * 65
            };
            // (He drives, stands at 15 m for the pause, and drives on.)
            let x = if ms < 1_000 {
                ms as f32 / 65.
            } else {
                15. + ms.saturating_sub(2_000) as f32 / 65.
            };
            now.place = Some([x, 0., 10.]);
            now.check = [18., 4., 10., 0.];
            now.radius = 80.;
            now.mask = 3;
            now.reads = if paused { 40 } else { 2 };
            if paused && (ms / 65) % 2 == 0 {
                (now.system, now.live, now.area) = (2, [0, 1], true);
            }
            // (The loader's list stays as it is for a while after the pause.)
            if (1_000..2_500).contains(&ms) {
                now.slots = vec![
                    (7, 0x180),
                    (12, if ms < 1_500 { 0x100 } else { 0x180 }),
                    (15, 0x80),
                ];
            }
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert!(line.starts_with("pause watch: pause 1 began 0.9"), "{line}");
        assert!(line.contains("flags (system 0x2, user 0, game 0; set 8 times; live requests at most kind 1: 0, kind 2: 1;"), "{line}");
        assert!(line.contains("the game timer stood"), "{line}");
        assert!(!line.contains("the place stood"), "{line}");
        assert!(
            line.contains("is 5.0 m from the player, radius 80.0, mask 0x3; reads in flight"),
            "{line}"
        );
        assert!(line.contains("40 at most"), "{line}");
        assert!(line.contains("wanted slots without flags 0x180 at the start: 2; got them or left the list (slot@ms): 12@5"), "{line}");
        assert!(
            line.contains("still without at the end (slot:flags): 15:0x80"),
            "{line}"
        );
        assert_eq!(tracker.said.0, 1);
        assert!((0.95..1.2).contains(&tracker.said.1), "{}", tracker.said.1);
        assert!(
            tracker
                .summary()
                .starts_with("pause watch: so far 1 pauses, ")
        );
    }

    /// The place stands after a drive while the game timer goes on, and no
    /// flag is set: a pause by the place. Standing after a walk's slow end
    /// is none.
    #[test]
    fn a_car_held_under_a_running_timer_is_a_pause_by_the_place() {
        let mut tracker = Tracker::default();
        let lines = run(&mut tracker, 0, 3_000, |ms, now| {
            now.timer = ms / 65 * 65;
            let frame = if (1_000..1_800).contains(&ms) {
                1_000 / 65
            } else if ms < 1_000 {
                ms / 65
            } else {
                (ms - 800) / 65
            };
            now.place = Some([frame as f32 * 2., 0., 10.]);
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains(
                "why: the place stood while the game timer went; the player at 0.03,0.00 km"
            ),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("wanted slots: none read"), "{}", lines[0]);
        let mut walk = Tracker::default();
        let lines = run(&mut walk, 0, 3_000, |ms, now| {
            now.timer = ms / 65 * 65;
            now.place = Some([(ms.min(1_000) / 65) as f32 * 0.05, 0., 10.]);
        });
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// The game timer crawls for two seconds at a third of its pace and
    /// never stands: a pause by its pace, with the milliseconds lost. Long
    /// frames alone (the timer makes its 1/15 s a frame) are none.
    #[test]
    fn a_crawling_timer_is_a_pause_and_long_frames_are_not() {
        let mut tracker = Tracker::default();
        let lines = run(&mut tracker, 0, 4_000, |ms, now| {
            let frame = ms / 65;
            let slow = frame.clamp(15, 46) - 15;
            now.timer = (frame - slow) * 65 + slow * 20;
            now.place = Some([now.timer as f32 / 65., 0., 10.]);
        });
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0]
                .contains("why: the game timer went slower than 0.6 of what was due; the player"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("the game timer +620 ms of 2015 ms due (1395 ms lost)"),
            "{}",
            lines[0]
        );
        let mut long = Tracker::default();
        let lines: Vec<String> = (0..4_000u32)
            .step_by(5)
            .filter_map(|ms| {
                let frame = ms / 150;
                long.look(&Sample {
                    wall: f64::from(ms) / 1e3,
                    frame,
                    timer: frame * 67,
                    oldest_queue: 0xff,
                    ..Sample::default()
                })
            })
            .collect();
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// The threads' line: the most processor time first, and those at the
    /// title's idle priority apart.
    #[test]
    fn the_threads_line_names_the_busiest_and_the_idle_ones() {
        let rows = vec![
            (556, 0, 9_000_000),
            (31, IDLE, 20_000),
            (40, IDLE, 0),
            (7, 2, 4_000_000),
            (9, 0, 0),
        ];
        assert_eq!(
            threads_line(3, 1.167, 1.5, rows),
            "pause watch: pause 3 threads: processor time over 1500 ms around the pause of 1167 ms (5 threads, 1302 ms in all, 0.87 cores); the most: 556 p0 900 ms, 7 p2 400 ms, 31 p-15 2 ms; at priority -15: 2 threads, 2 ms in all: 31 p-15 2 ms, 40 p-15 0 ms"
        );
    }

    /// One frame with a flag is counted, not said.
    #[test]
    fn a_pause_of_one_look_is_counted_not_said() {
        let mut tracker = Tracker::default();
        let lines = run(&mut tracker, 0, 1_000, |ms, now| {
            now.timer = ms / 65 * 65;
            now.user = u8::from(ms == 500);
        });
        assert!(lines.is_empty(), "{lines:?}");
        assert_eq!((tracker.said.0, tracker.short.0), (0, 1));
    }

    #[test]
    fn a_place_is_metres_with_the_sector_words() {
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&10.5f32.to_le_bytes());
        bytes[4..8].copy_from_slice(&(-3.0f32).to_le_bytes());
        bytes[8..12].copy_from_slice(&40.0f32.to_le_bytes());
        bytes[12..14].copy_from_slice(&(-2i16).to_le_bytes());
        bytes[14..16].copy_from_slice(&1i16.to_le_bytes());
        assert_eq!(place_of(&bytes), Some([-53.5, 29.0, 40.0]));
        bytes[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(place_of(&bytes), None);
    }
}
