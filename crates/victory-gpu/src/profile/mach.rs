//! mac: the profile's view through Mach (`VICTORY_PROFILE_MACH=1`, off by
//! default).
//!
//! Wine stops a thread for `SuspendThread` with a signal, and under Rosetta
//! that signal ends a thread that is handling a fault ("nested exception on
//! signal stack"). So the PE sampler leaves alone the threads that take
//! faults all the time: the title's pool. Through Mach (`thread_suspend`,
//! `thread_get_state` in the bridge) a thread is stopped in the kernel, with
//! no signal, wherever it is: in the title's code, in Wine's unix side, in a
//! signal handler. Its registers are the x86 ones Rosetta keeps.
//!
//! A look gives the thread's Mach run state (read before the stop), its own
//! instruction pointer, and the PE context to walk: its own when it is on
//! its PE stack, else the one found on the stack it is on (a signal
//! context, or Wine's system call frame). Each look is put in a group (the
//! thread's Mach base priority: Wine gives the pool 36-40, the title's
//! workers 30-31) and a kind of code ([`Where`]); the report sums them, with
//! the CPU time Mach counts for the group's threads.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use super::report::{Count, Kind, Scale};

/// Mach run states (`TH_STATE_*`).
pub(crate) const RUNNING: u64 = 1;
pub(crate) const WAITING: u64 = 3;
pub(crate) const UNINTERRUPTIBLE: u64 = 4;

/// Where a thread started, in its group.
pub(crate) const STARTED_TITLE: u64 = 0;
pub(crate) const STARTED_RUNTIME: u64 = 1;
pub(crate) const STARTED_SYSTEM: u64 = 2;
pub(crate) const STARTED_UNKNOWN: u64 = 3;

/// A group: threads of one Mach base priority that started in one kind of
/// image (the title's workers and ours can share a priority).
pub(crate) fn group(priority: u64, started: u64) -> u64 {
    priority << 2 | started & 3
}

fn group_words(group: u64) -> String {
    let started = ["the title", "victory.exe", "Windows DLLs", "no image"][(group & 3) as usize];
    format!("priority {}, started in {started}", group >> 2)
}

/// Where a look found a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Where {
    /// In the title's images.
    Title,
    /// In victory.exe.
    Runtime,
    /// In other PE images (Wine's PE DLLs).
    System,
    /// With `KiUserExceptionDispatcher` among its PE frames: dispatching an
    /// exception to the vectored handlers, or continuing after one,
    /// wherever its instruction pointer is.
    Dispatch,
    /// In a signal handler (a signal context on the stack it is on): a
    /// fault or trap being handled on the unix side before any dispatch.
    Signal,
    /// Unix side: Wine's libraries (`ntdll.so`, `win32u.so`...).
    Wine,
    /// Unix side: a system call (`libsystem_kernel`).
    Kernel,
    /// Unix side: the rest of libSystem (pthread, platform, malloc...).
    LibSystem,
    /// Unix side: our Metal bridge.
    Bridge,
    /// Unix side: Apple's frameworks (Metal, the GPU driver, Foundation...).
    Apple,
    /// Unix side: another library.
    Other,
    /// No image at all.
    Nowhere,
}

impl Where {
    fn words(self) -> &'static str {
        match self {
            Where::Title => "title code",
            Where::Runtime => "runtime (victory.exe)",
            Where::System => "Windows DLLs (Wine's PE side)",
            Where::Dispatch => "exception dispatch (KiUserExceptionDispatcher below)",
            Where::Signal => "signal handler (unix side, before dispatch)",
            Where::Wine => "unix: Wine (ntdll.so, win32u.so...)",
            Where::Kernel => "unix: system call (libsystem_kernel)",
            Where::LibSystem => "unix: libSystem (pthread, platform, malloc...)",
            Where::Bridge => "unix: our Metal bridge",
            Where::Apple => "unix: Apple frameworks",
            Where::Other => "unix: other library",
            Where::Nowhere => "unix: no image",
        }
    }
}

/// The kind of unix code an image file holds.
pub(crate) fn unix_kind(image: &str) -> Where {
    let lower = image.to_ascii_lowercase();
    if lower.is_empty() {
        Where::Nowhere
    } else if lower.starts_with("victory_metal") {
        Where::Bridge
    } else if lower == "libsystem_kernel.dylib" {
        Where::Kernel
    } else if lower.starts_with("libsystem_")
        || lower.starts_with("libdyld")
        || lower.starts_with("libobjc")
        || lower.starts_with("libc++")
        || lower.starts_with("libdispatch")
        || lower == "dyld"
    {
        Where::LibSystem
    } else if lower.ends_with(".so") || lower.starts_with("libwine") || lower.starts_with("wine") {
        Where::Wine
    } else if !lower.contains('.') || lower.starts_with("libmetal") || lower.starts_with("libxpc") {
        // Frameworks are files without an extension (Metal, IOKit,
        // CoreFoundation, AGXMetalG13X...).
        Where::Apple
    } else {
        Where::Other
    }
}

/// Where a look found a thread: `found` as the bridge says (1: a signal
/// context on the stack it is on), `dispatch` whether its PE frames hold
/// the exception dispatcher, `pe` the kind of PE image its own instruction
/// pointer is in, `image` the unix image it is in otherwise.
pub(crate) fn classify(found: u64, dispatch: bool, pe: Option<Kind>, image: &str) -> Where {
    if dispatch {
        Where::Dispatch
    } else if found == 1 {
        Where::Signal
    } else {
        match pe {
            Some(Kind::Title) => Where::Title,
            Some(Kind::Runtime) => Where::Runtime,
            Some(Kind::System) => Where::System,
            None => unix_kind(image),
        }
    }
}

/// Time by run state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct States {
    /// Runnable: on a core, or waiting for one.
    pub(crate) running: Count,
    /// Blocked (a wait, a message: a fault's delivery under Rosetta too).
    pub(crate) waiting: Count,
    /// Blocked without interruption (a page coming in, a kernel lock).
    pub(crate) uninterruptible: Count,
    /// Stopped (by another thread's suspension), or another state.
    pub(crate) other: Count,
}

impl States {
    fn add(&mut self, state: u64, us: u64) {
        let c = match state {
            RUNNING => &mut self.running,
            WAITING => &mut self.waiting,
            UNINTERRUPTIBLE => &mut self.uninterruptible,
            _ => &mut self.other,
        };
        c.samples += 1;
        c.us += us;
    }

    fn all_us(&self) -> u64 {
        self.running.us + self.waiting.us + self.uninterruptible.us + self.other.us
    }
}

/// The PE frames kept for a blocked look: where the PE side called down.
pub(crate) const WAIT_FRAMES: usize = 5;

/// The sums of a group of threads.
#[derive(Debug, Default)]
pub(crate) struct Group {
    pub(crate) threads: BTreeSet<u32>,
    pub(crate) by_where: BTreeMap<Where, States>,
    /// Unix places (image!symbol) by run state.
    pub(crate) unix: HashMap<String, States>,
    /// Runnable looks in PE code by function start (0: none known).
    pub(crate) functions: HashMap<u64, Count>,
    /// Blocked looks by their first PE frames.
    pub(crate) waits: HashMap<[u64; WAIT_FRAMES], Count>,
}

/// One look, as the sampler hands it over.
#[derive(Clone, Debug)]
pub(crate) struct Look<'a> {
    pub(crate) thread: u32,
    pub(crate) group: u64,
    pub(crate) state: u64,
    pub(crate) us: u64,
    pub(crate) place: Where,
    /// `image!symbol` for a unix place.
    pub(crate) unix: Option<&'a str>,
    /// Where the PE function holding the thread's own instruction pointer
    /// starts (0: unknown, or not in PE code).
    pub(crate) function: u64,
    /// The PE frames: the instruction pointer of the PE context walked,
    /// then return addresses.
    pub(crate) frames: &'a [u64],
}

/// Everything the Mach view counts.
#[derive(Debug, Default)]
pub(crate) struct Totals {
    pub(crate) groups: BTreeMap<u64, Group>,
    pub(crate) looks: u64,
    pub(crate) failed: u64,
    /// Looks by what the bridge found: 0 nothing (or on the PE stack), 1 a
    /// signal context, 2 Wine's system call frame.
    pub(crate) found: [u64; 3],
    /// Looks off the PE stack where no PE context was found.
    pub(crate) lost_context: u64,
    pub(crate) held_ns: u64,
    pub(crate) held_max_ns: u64,
    /// Looks held over 1, 10 and 100 ms.
    pub(crate) held_over: [u64; 3],
    /// Rounds polled, and samples taken again without a stop (the thread
    /// had not run since its last look).
    pub(crate) polls: u64,
    pub(crate) repeats: u64,
    /// Threads paired by their TSD (1) or by their stack pointer (2), and
    /// watched threads not paired (yet).
    pub(crate) paired: [u64; 3],
    pub(crate) unpaired: u64,
    /// Signal contexts found with no `_sigtramp` among the unix callers:
    /// left on the stack by an earlier signal, not the thread's now
    /// (counted in `found[1]`, taken as nothing found).
    pub(crate) stale_signal: u64,
}

const MOST_UNIX: usize = 4096;
const MOST_WAITS: usize = 8192;

impl Totals {
    pub(crate) fn add(&mut self, look: &Look) {
        let g = self.groups.entry(look.group).or_default();
        g.threads.insert(look.thread);
        g.by_where.entry(look.place).or_default().add(look.state, look.us);
        if let Some(name) = look.unix
            && (g.unix.len() < MOST_UNIX || g.unix.contains_key(name))
        {
            g.unix.entry(name.to_string()).or_default().add(look.state, look.us);
        }
        if look.state == RUNNING {
            if matches!(look.place, Where::Title | Where::Runtime | Where::System) {
                let c = g.functions.entry(look.function).or_default();
                c.samples += 1;
                c.us += look.us;
            }
        } else if !look.frames.is_empty() {
            let mut key = [0; WAIT_FRAMES];
            for (k, &f) in key.iter_mut().zip(look.frames) {
                *k = f;
            }
            if g.waits.len() < MOST_WAITS || g.waits.contains_key(&key) {
                let c = g.waits.entry(key).or_default();
                c.samples += 1;
                c.us += look.us;
            }
        }
    }

    /// The Mach view, for the end of the report.
    /// `cpu`: Mach's CPU time of each group's threads in the window (ns).
    pub(crate) fn render(
        &self,
        scale: Scale,
        seconds: f64,
        cpu: &BTreeMap<u64, u64>,
        name: &dyn Fn(u64) -> String,
        function: &dyn Fn(u64) -> String,
    ) -> String {
        let mut out = String::new();
        let unit = scale.unit();
        let _ = writeln!(
            out,
            "\n== Mach view (VICTORY_PROFILE_MACH=1): threads stopped through Mach, no signal; {} looks ({} failed), held {:.1} us on average, {} us at most",
            self.looks,
            self.failed,
            self.held_ns as f64 / 1000.0 / self.looks.max(1) as f64,
            self.held_max_ns / 1000
        );
        let _ = writeln!(
            out,
            "paired: {} by the TEB in their TSD, {} by their stack pointer; {} watched threads not paired (looked at the Wine way, as before)",
            self.paired[1], self.paired[2], self.unpaired
        );
        let _ = writeln!(
            out,
            "looks held over 1 ms: {}, over 10 ms: {}, over 100 ms: {}; {} rounds polled every paired thread's state and CPU time; \
             {} samples taken again without a stop (not runnable, no CPU time since the thread's last look)",
            self.held_over[0], self.held_over[1], self.held_over[2], self.polls, self.repeats
        );
        let _ = writeln!(
            out,
            "looks off the PE stack: {} in a signal handler, {} in a Wine system call, {} with no PE context found; \
             {} more signal contexts had no _sigtramp among the unix callers (an earlier signal's, left on the stack: \
             taken as no context)",
            self.found[1] - self.stale_signal,
            self.found[2],
            self.lost_context,
            self.stale_signal
        );
        let _ = writeln!(
            out,
            "runnable = Mach's TH_STATE_RUNNING: on a core or waiting for one; on core = Mach's CPU time of the group's threads in the window; \
             runnable minus on core is about the time they waited for a core. Blocked at a PE instruction outside every system call \
             (title, runtime) is a fault's delivery under Rosetta (its exception message), or a page coming in (uninterruptible)."
        );
        let mut order: Vec<(&u64, &Group)> = self.groups.iter().collect();
        order.sort_unstable_by(|a, b| {
            let all = |g: &Group| g.by_where.values().map(|s| s.running.us).sum::<u64>();
            all(b.1).cmp(&all(a.1)).then(b.0.cmp(a.0))
        });
        for (group, g) in order {
            let cpu_ns = cpu.get(group).copied().unwrap_or(0);
            let mut whole = States::default();
            for s in g.by_where.values() {
                whole.running += s.running;
                whole.waiting += s.waiting;
                whole.uninterruptible += s.uninterruptible;
                whole.other += s.other;
            }
            let _ = writeln!(
                out,
                "\n-- {}: {} threads; runnable {:.2} {unit}, on core {:.2} ({:.2} cores), blocked {:.2}, uninterruptible {:.2}, stopped or other {:.2}",
                group_words(*group),
                g.threads.len(),
                scale.per(whole.running.us),
                scale.per(cpu_ns / 1000),
                cpu_ns as f64 / 1e9 / seconds.max(1e-9),
                scale.per(whole.waiting.us),
                scale.per(whole.uninterruptible.us),
                scale.per(whole.other.us)
            );
            let _ = writeln!(
                out,
                "  {:>8} {:>6} {:>8} {:>8} {:>8}  where (by the thread's own instruction pointer)",
                "runnable", "share", "blocked", "uninter", "other"
            );
            let mut rows: Vec<(&Where, &States)> = g.by_where.iter().collect();
            rows.sort_unstable_by(|a, b| b.1.running.us.cmp(&a.1.running.us).then(b.1.all_us().cmp(&a.1.all_us())));
            for (w, s) in rows {
                let _ = writeln!(
                    out,
                    "  {:8.2} {:5.1}% {:8.2} {:8.2} {:8.2}  {}",
                    scale.per(s.running.us),
                    share(s.running.us, whole.running.us),
                    scale.per(s.waiting.us),
                    scale.per(s.uninterruptible.us),
                    scale.per(s.other.us),
                    w.words()
                );
            }
            let mut unix: Vec<(&String, &States)> = g.unix.iter().collect();
            unix.sort_unstable_by(|a, b| b.1.all_us().cmp(&a.1.all_us()).then(a.0.cmp(b.0)));
            if !unix.is_empty() {
                let _ = writeln!(
                    out,
                    "  unix places, with up to 3 unix callers ({unit}: runnable, blocked, uninterruptible)"
                );
                for (place, s) in unix.into_iter().take(25) {
                    let _ = writeln!(
                        out,
                        "  {:8.2} {:8.2} {:8.2}  {place}",
                        scale.per(s.running.us),
                        scale.per(s.waiting.us),
                        scale.per(s.uninterruptible.us)
                    );
                }
            }
            let mut functions: Vec<(&u64, &Count)> = g.functions.iter().collect();
            functions.sort_unstable_by(|a, b| b.1.us.cmp(&a.1.us).then(a.0.cmp(b.0)));
            if !functions.is_empty() {
                let _ = writeln!(out, "  runnable in PE code, by function ({unit})");
                for (&f, c) in functions.into_iter().take(15) {
                    let _ = writeln!(out, "  {:8.2}  {}", scale.per(c.us), function(f));
                }
            }
            let mut waits: Vec<(&[u64; WAIT_FRAMES], &Count)> = g.waits.iter().collect();
            waits.sort_unstable_by(|a, b| b.1.us.cmp(&a.1.us).then(a.0.cmp(b.0)));
            if !waits.is_empty() {
                let _ = writeln!(
                    out,
                    "  not runnable, by PE frames ({unit}; the PE instruction pointer, then return addresses)"
                );
                for (key, c) in waits.into_iter().take(12) {
                    let names: Vec<String> = key.iter().take_while(|&&f| f != 0).map(|&f| name(f)).collect();
                    let _ = writeln!(out, "  {:8.2}  {}", scale.per(c.us), names.join(" <- "));
                }
            }
        }
        out
    }
}

fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { part as f64 * 100.0 / whole as f64 }
}

impl std::ops::AddAssign for States {
    fn add_assign(&mut self, other: States) {
        self.running += other.running;
        self.waiting += other.waiting;
        self.uninterruptible += other.uninterruptible;
        self.other += other.other;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_images_fall_in_their_kinds() {
        assert_eq!(unix_kind("ntdll.so"), Where::Wine);
        assert_eq!(unix_kind("win32u.so"), Where::Wine);
        assert_eq!(unix_kind("libsystem_kernel.dylib"), Where::Kernel);
        assert_eq!(unix_kind("libsystem_pthread.dylib"), Where::LibSystem);
        assert_eq!(unix_kind("libsystem_platform.dylib"), Where::LibSystem);
        assert_eq!(unix_kind("victory_metal.so"), Where::Bridge);
        assert_eq!(unix_kind("Metal"), Where::Apple);
        assert_eq!(unix_kind("AGXMetalG13X"), Where::Apple);
        assert_eq!(unix_kind("libfreetype.6.dylib"), Where::Other);
        assert_eq!(unix_kind(""), Where::Nowhere);
    }

    #[test]
    fn dispatch_and_signals_come_before_the_instruction_pointer() {
        assert_eq!(classify(0, true, Some(Kind::Runtime), ""), Where::Dispatch);
        assert_eq!(classify(1, true, None, "ntdll.so"), Where::Dispatch);
        assert_eq!(classify(1, false, None, "ntdll.so"), Where::Signal);
        assert_eq!(classify(2, false, None, "libsystem_kernel.dylib"), Where::Kernel);
        assert_eq!(classify(0, false, Some(Kind::Title), ""), Where::Title);
        assert_eq!(classify(0, false, Some(Kind::System), ""), Where::System);
    }

    #[test]
    fn looks_are_summed_by_group_place_and_state() {
        let mut t = Totals::default();
        let frames = [0x1000, 0x2000];
        let look = |thread, group, state, us, place, unix| Look {
            thread,
            group,
            state,
            us,
            place,
            unix,
            function: 0x900,
            frames: &frames,
        };
        let (title_38, ours_31) = (group(38, STARTED_TITLE), group(31, STARTED_RUNTIME));
        t.add(&look(4, title_38, RUNNING, 1000, Where::Title, None));
        t.add(&look(8, title_38, WAITING, 500, Where::Title, None));
        t.add(&look(8, title_38, WAITING, 300, Where::Kernel, Some("libsystem_kernel.dylib!__psynch_cvwait")));
        t.add(&look(12, ours_31, RUNNING, 200, Where::Runtime, None));
        let pool = &t.groups[&title_38];
        assert_eq!(pool.threads.len(), 2);
        let title = pool.by_where[&Where::Title];
        assert_eq!(title.running, Count { samples: 1, us: 1000 });
        assert_eq!(title.waiting, Count { samples: 1, us: 500 });
        assert_eq!(pool.functions[&0x900], Count { samples: 1, us: 1000 });
        assert_eq!(pool.waits[&[0x1000, 0x2000, 0, 0, 0]], Count { samples: 2, us: 800 });
        assert_eq!(pool.unix["libsystem_kernel.dylib!__psynch_cvwait"].waiting.us, 300);
        assert_eq!(t.groups[&ours_31].by_where[&Where::Runtime].running.us, 200);
        let cpu = BTreeMap::from([(title_38, 500_000_000)]);
        let text = t.render(Scale { frames: 1, seconds: 1.0 }, 1.0, &cpu, &|a| format!("{a:#x}"), &|a| format!("{a:#x}"));
        assert!(
            text.contains(
                "-- priority 38, started in the title: 2 threads; runnable 1.00 ms/f, on core 500.00 (0.50 cores)"
            ),
            "{text}"
        );
        assert!(text.contains("-- priority 31, started in victory.exe: 1 threads"), "{text}");
        assert!(text.contains("0x1000 <- 0x2000"), "{text}");
    }
}
