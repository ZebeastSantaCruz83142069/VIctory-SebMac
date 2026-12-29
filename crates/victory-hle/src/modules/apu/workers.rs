//! mac: `VICTORY_APU_THREADS=<1 to 4>` (off by default): the title's Opus packets are decoded by threads of their own,
//! not by the thread that queues the command.
//!
//! The title queues its commands from its mixer, and without the switch each packet is decoded there and then: about a
//! quarter of that thread's work (profile k4, 23 December 2026), on a thread that had 5.0 ms of work and 2.8 ms of
//! waiting for each block of 5.33 ms and so made 69 % of the sound it owed (Nina, 27 December 2026, run QV2d). With the
//! switch the queueing only notes the command and hands it on; a thread decodes it and the result is there when it is
//! done.
//!
//! What stays as it was:
//!
//! - The order of the results is the order of the commands, over all streams: a result is given out only when it and
//!   every one queued before it are done. Until then the title is told there is none yet, which it polls for.
//! - A stream is always one thread's (its number modulo the threads), and its decoder lives there: activating,
//!   resetting, deactivating and decoding it go through that thread's queue in the order they were queued.
//! - The bytes. The decoder and the packets are the same, and so is the way floats are computed: a thread takes the
//!   float control word of the thread that queued the command (the title sets flushing of very small numbers there),
//!   before it decodes.
//! - The title's memory. A packet and its output lie in the connection's memory; disconnecting waits until nothing is
//!   under way before that memory is given back.
//!
//! A command is copied whole as it is queued (the title's structure is on its stack). A thread that fails within a
//! command still marks its result done, with the bad-packet error, so that the queue cannot stand for ever.
//!
//! Adapted from ZverDVD 0.6.5 (098a8d38, GPL-3.0-or-later). Workers use
//! the same priority policy as the other audio and streaming workers here.
//! A queued call using external buffers can lose permission to access them
//! on timeout. A decoder already using them must finish before return.
//!
//! A packet and its output are taken to lie in the connection's memory, which is what the title is given it for. A
//! command that names a place outside it is still handed to its thread, in its order, but the queueing waits for it:
//! the place is then the title's for as long as it is written to, as without the switch; counted and said.
//!
//! Disconnecting waits for the work under way, but not for ever: after five seconds it says so and gives neither the
//! memory nor the event back (a thread may still write there; what is lost is the memory, once).
//!
//! A line every five seconds, written by a thread and not by the title's (Lada went through what each number says):
//! - commands handed on, and the time the thread that queued them spent on that, by the clock, the waits for our
//!   locks in it;
//! - the time they took to decode: by the clock, which counts the time a decoding thread stood without a core, and
//!   processor time for Process commands when VICTORY_CPU_LOAD=1 and the Metal bridge can report it;
//! - the longest queue of one thread as a command was added, that command with it (1: the thread was free, or busy
//!   with one);
//! - from a command's queueing until its result could be taken (it and all before it done): the longest, and how many
//!   took more than 2 ms and more than a block of 5.33 ms;
//! - results the title asked for before they were done (each counted once, however often it asked), and how long it
//!   then was until they were: together, and the longest. That is what the title's sound waited;
//! - commands whose places were outside the connection's memory.
//! What is left at a disconnect is said then.
//!
//! After vodka (`crates/larp-hle/src/modules/apu.rs` and `apu/workers.rs`: results in the order of submission, a
//! stream to one queue, a count of work in flight that disconnecting waits for) and the WinMac port (f3376aa, froziik);
//! both GPL-3.0-or-later. The code here is ours.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::SetEvent;

use super::super::xasync::E_INVALIDARG;
use super::super::xgameruntime::{HRESULT, S_OK};
use super::{
    ALREADY_ACTIVE, ApuResult, BAD_PACKET, CommandId, INVALID_COMMAND, INVALID_STREAM, Opus, PENDING_RESULTS, Process, QUEUE_FULL, SIGNAL,
};

/// The switch.
pub(super) const SWITCH: &str = "VICTORY_APU_THREADS";
/// The most threads it gives.
const MOST: usize = 4;
/// How often the line is written.
const LINE_EVERY: Duration = Duration::from_secs(5);
/// Results later than these after their queueing are counted: the title's beat, and one block of its sound.
const LATE: [Duration; 2] = [Duration::from_micros(2_000), Duration::from_micros(5_333)];
/// How long disconnecting, and the queueing of a command with a place outside the connection's memory, wait for work.
const WAIT_AT_MOST: Duration = Duration::from_secs(5);

/// The threads the switch's `text` asks for: 0 without it; an error for what is no number of threads.
fn threads_of(text: Option<&str>) -> Result<usize, ()> {
    match text.map(str::trim) {
        None | Some("" | "0") => Ok(0),
        Some(n) => n.parse::<usize>().ok().filter(|n| (1..=MOST).contains(n)).ok_or(()),
    }
}

/// The threads the switch asks for, read and said once.
pub(super) fn asked() -> usize {
    static ASKED: OnceLock<usize> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let text = std::env::var(SWITCH).ok();
        match threads_of(text.as_deref()) {
            Ok(0) => 0,
            Ok(threads) => {
                tracing::info!("{SWITCH}={threads}: Opus packets are decoded by {threads} threads of their own, not by the thread that queues them");
                threads
            }
            Err(()) => {
                tracing::warn!("{SWITCH}={:?} is not 1 to {MOST}: off", text.unwrap_or_default());
                0
            }
        }
    })
}

/// The float control word of the calling thread: what a decoding thread takes over, so that it computes as the thread
/// that queued the command would have.
pub(super) mod floats {
    /// The control bits alone (masks, rounding, flushing), not what happened so far.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn get() -> u64 {
        let mut word = 0u32;
        // SAFETY: this thread's MXCSR is stored into a local.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut word, options(nostack)) };
        u64::from(word & 0xFFC0)
    }

    /// (Never put into its caller: what is computed around it is not to be moved across it.)
    #[cfg(target_arch = "x86_64")]
    #[inline(never)]
    pub(crate) fn set(word: u64) {
        let word = word as u32;
        // SAFETY: this thread's MXCSR is loaded from a local; a thread of ours that only decodes.
        unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const word, options(nostack)) };
    }

    /// "Denormals are zeros" and "flush to zero": for the tests.
    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) const FLUSH: u64 = 0x8040;

    /// (The native ARM64 build of the program: what the translator made of the title's control word is this thread's
    /// FPCR, and that is what native code computes by.)
    #[cfg(target_arch = "arm64ec")]
    pub(crate) fn get() -> u64 {
        let word: u64;
        // SAFETY: reads this thread's FPCR.
        unsafe { std::arch::asm!("mrs {}, fpcr", out(reg) word, options(nomem, nostack)) };
        word
    }

    #[cfg(target_arch = "arm64ec")]
    #[inline(never)]
    pub(crate) fn set(word: u64) {
        // SAFETY: writes this thread's FPCR; a thread of ours that only decodes.
        unsafe { std::arch::asm!("msr fpcr, {}", in(reg) word, options(nostack)) };
    }

    /// FZ, "flush to zero": for the tests.
    #[cfg(all(test, target_arch = "arm64ec"))]
    pub(crate) const FLUSH: u64 = 1 << 24;

    #[cfg(not(any(target_arch = "x86_64", target_arch = "arm64ec")))]
    pub(crate) fn get() -> u64 {
        0
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "arm64ec")))]
    pub(crate) fn set(_: u64) {}

    /// Gives the thread the word `word` if it has another.
    pub(crate) fn restore(word: u64) {
        if get() != word {
            set(word);
        }
    }

    /// The thread's word as it was, given back when this goes. In the native ARM64 build under Apple's translator the
    /// system's clock ([`std::time::Instant::now`]), its SRW locks and critical sections leave a thread with an FPCR of
    /// 0 (measured on 28 December 2026, Wine 11.23): a thread of the title's that we read the clock on would go back to
    /// its mix without the flushing it had set, and a thread of ours would decode without it.
    pub(crate) struct Kept(pub(crate) u64);

    pub(crate) fn keep() -> Kept {
        Kept(get())
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            restore(self.0);
        }
    }
}

/// What a command asks of its stream's thread, copied whole as it is queued: the title's structure is on its stack and
/// lives only until the call returns. (A packet is not copied: it lies in the connection's memory.)
pub(super) enum Work {
    Activate { channels: u32 },
    Deactivate,
    Reset,
    Notify,
    Process(Process),
    /// (For a test: the result's `state_data` is the float control word the thread has as it runs this.)
    #[cfg(test)]
    Floats,
    /// (For a test: the result's `state_data` is how many of these the thread has run.)
    #[cfg(test)]
    Count,
}

struct Job {
    /// The command's place among all of the connection's, counted from its first.
    ticket: u64,
    id: CommandId,
    work: Work,
    /// The float control word of the thread that queued it.
    floats: u64,
    /// Permission to borrow a packet or output outside this connection.
    /// Allocated only when the enqueue call has to wait.
    external: Option<Arc<External>>,
}

/// Whether `length` bytes at `at` lie in `memory` (start and end). Nothing at all lies anywhere: such a command reads
/// and writes nothing.
fn within(memory: (usize, usize), at: usize, length: u32) -> bool {
    (at == 0 || length == 0) || (at >= memory.0 && at.checked_add(length as usize).is_some_and(|end| end <= memory.1))
}

// SAFETY: a packet and output belong to the connection until Pool::close
// has drained all jobs. The caller keeps any external buffers alive until
// enqueue returns. They are read/written only while the permission mutex
// is held, and never after permission has been revoked.
unsafe impl Send for Job {}

/// A result's place, in the order of the commands.
struct Slot {
    result: ApuResult,
    done: bool,
    /// When the title first asked for a result while this one, not yet done, was the first.
    asked: Option<Instant>,
    /// When its command was queued.
    queued: Instant,
}

/// The results in the order of the commands, and the counts the title is told.
struct Order {
    slots: VecDeque<Slot>,
    /// The ticket of the first of `slots`.
    first: u64,
    /// How many of `slots`, from the first on, are done: what can be taken now.
    ready: usize,
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    commands: u32,
    dequeued: u32,
}

#[derive(Default)]
struct Jobs {
    list: VecDeque<Job>,
    /// The thread waits for a job: only then is it woken, for each waking costs the title's thread a call of the system.
    sleeping: bool,
    closed: bool,
}

struct Queue {
    jobs: Mutex<Jobs>,
    wake: Condvar,
}

/// What the line says, since the last one.
#[derive(Default)]
struct Counts {
    handed_on: AtomicU64,
    decode_ns: AtomicU64,
    queueing_ns: AtomicU64,
    longest: AtomicU32,
    /// From a command's queueing to its result: the longest, and how many were later than each of [`LATE`].
    slowest_ns: AtomicU64,
    late: [AtomicU64; 2],
    /// Sampled processor time and the number of Process commands sampled.
    decode_cpu_ns: AtomicU64,
    decode_cpu_of: AtomicU64,
    /// Results the title asked for before they were done, and how long it was from the asking until they were.
    asked_early: AtomicU64,
    asked_wait_ns: AtomicU64,
    asked_longest_ns: AtomicU64,
    /// Commands whose packet or output was outside the connection's memory.
    outside: AtomicU64,
}

struct Shared {
    order: Mutex<Order>,
    queues: Vec<Queue>,
    /// Jobs queued and not yet done.
    in_flight: AtomicU32,
    /// Disconnecting waits for `in_flight` to be 0: said then, under `idle_lock`.
    closing: AtomicBool,
    idle_lock: Mutex<()>,
    idle: Condvar,
    /// The connection's event (0: none) and options.
    event: usize,
    options: u32,
    per_stream: u32,
    /// The connection's memory, from its start to its end, and which connection of the process's this is.
    memory: (usize, usize),
    number: u32,
    counts: Counts,
    /// When the line was last written.
    said: Mutex<Instant>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A connection's decoding threads.
pub(super) struct Pool {
    streams: usize,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

/// A result as it is before its command has run.
fn fresh(id: CommandId) -> ApuResult {
    ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    }
}

impl Pool {
    pub(super) fn has_stream(&self, index: usize) -> bool {
        index < self.streams
    }

    /// `threads` threads for a connection of `streams` streams; `None` where a thread could not be started (said; the
    /// connection then decodes as without the switch).
    pub(super) fn new(threads: usize, streams: usize, event: HANDLE, options: u32, per_stream: u32, memory: (usize, usize)) -> Option<Pool> {
        static CONNECTIONS: AtomicU32 = AtomicU32::new(0);
        let threads = threads.min(MOST);
        if threads == 0 {
            return None;
        }
        let shared = Arc::new(Shared {
            order: Mutex::new(Order { slots: VecDeque::new(), first: 0, ready: 0, queued: vec![0; streams], commands: 0, dequeued: 0 }),
            queues: (0..threads).map(|_| Queue { jobs: Mutex::new(Jobs::default()), wake: Condvar::new() }).collect(),
            in_flight: AtomicU32::new(0),
            closing: AtomicBool::new(false),
            idle_lock: Mutex::new(()),
            idle: Condvar::new(),
            event: event as usize,
            options,
            per_stream,
            memory,
            number: CONNECTIONS.fetch_add(1, Ordering::Relaxed) + 1,
            counts: Counts::default(),
            said: Mutex::new(Instant::now()),
        });
        let mut pool = Pool { streams, shared, threads: Vec::with_capacity(threads) };
        for index in 0..threads {
            let shared = pool.shared.clone();
            let spawned = std::thread::Builder::new().name(format!("victory APU decoder {index}")).spawn(move || work(&shared, index, streams));
            match spawned {
                Ok(thread) => pool.threads.push(thread),
                Err(why) => {
                    tracing::warn!("{SWITCH}: a decoding thread could not be started ({why}): Opus is decoded as without the switch");
                    let _ = pool.close();
                    return None;
                }
            }
        }
        Some(pool)
    }

    /// Queues the command `id` with what it asks, `None` for a kind that is none: the checks, their order and the
    /// answers of `XApuEnqueueCommand` without the switch, but that the work is handed on.
    pub(super) fn enqueue(&self, id: CommandId, work: Option<Work>, total: *mut u32) -> HRESULT {
        // Before anything else: the clock would lose it (`floats::Kept`).
        let floats = floats::keep();
        let began = Instant::now();
        let shared = &self.shared;
        let stream = id.stream as usize;
        let queue = &shared.queues[stream % shared.queues.len()];
        // A packet or an output outside the connection's memory: the title's own, alive for this call alone as far as
        // we know.
        let outside = match &work {
            Some(Work::Process(command)) => {
                let (input, input_length, output, output_length) = (command.input, command.input_length, command.output, command.output_length);
                !(within(shared.memory, input as usize, input_length) && within(shared.memory, output as usize, output_length))
            }
            _ => false,
        };
        let external = outside.then(|| Arc::new(External::default()));
        let (length, wake) = {
            let mut order = lock(&shared.order);
            if stream >= order.queued.len() {
                return INVALID_STREAM;
            }
            if order.queued[stream] >= shared.per_stream {
                return QUEUE_FULL;
            }
            let Some(work) = work else { return INVALID_COMMAND };
            order.queued[stream] += 1;
            order.commands = order.commands.wrapping_add(1);
            order.slots.push_back(Slot { result: fresh(id), done: false, asked: None, queued: began });
            if !total.is_null() {
                // SAFETY: optional out parameter.
                unsafe { total.write(order.commands) };
            }
            let ticket = order.first + order.slots.len() as u64 - 1;
            // (Before the job can be seen: disconnecting must not find nothing under way in between.)
            shared.in_flight.fetch_add(1, Ordering::AcqRel);
            // The job goes into its queue while the results' lock is still held: two of the title's threads that queue
            // for one stream at once then have their commands decoded in the order their results stand in, as without
            // the switch (Nina's review). No thread that decodes takes the results' lock while it holds its queue's.
            let mut jobs = lock(&queue.jobs);
            jobs.list.push_back(Job { ticket, id, work, floats: floats.0, external: external.clone() });
            (jobs.list.len() as u32, std::mem::take(&mut jobs.sleeping))
        };
        // (Woken behind both locks.)
        if wake {
            queue.wake.notify_one();
        }
        shared.counts.longest.fetch_max(length, Ordering::Relaxed);
        shared.counts.handed_on.fetch_add(1, Ordering::Relaxed);
        if let Some(permit) = external {
            // No ownership transfer for these buffers. A timeout must not
            // let the decoder access a caller's memory after we return.
            if shared.counts.outside.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::warn!("{SWITCH}: a command's packet or output is outside the connection's memory: the queueing waits for such a command (said once; the line counts them)");
            }
            if !permit.wait(began, WAIT_AT_MOST) {
                tracing::error!("{SWITCH}: external audio buffer wait exceeded {WAIT_AT_MOST:?}");
            }
        }
        shared.counts.queueing_ns.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        S_OK
    }

    /// The title asks for a result and none can be taken: noted once for the result that is the first, if it is under
    /// way.
    fn asked_early(&self, order: &mut Order) {
        if let Some(first) = order.slots.front_mut().filter(|first| first.asked.is_none()) {
            let _floats = floats::keep();
            first.asked = Some(Instant::now());
            self.shared.counts.asked_early.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `XApuDequeueResult`: the first result, once it is done.
    pub(super) fn dequeue(&self, out: *mut ApuResult) -> HRESULT {
        let mut order = lock(&self.shared.order);
        if order.ready == 0 {
            self.asked_early(&mut order);
            return PENDING_RESULTS;
        }
        let slot = order.slots.pop_front().expect("a result that is ready");
        order.first += 1;
        order.ready -= 1;
        let stream = { slot.result.id }.stream as usize;
        order.queued[stream] -= 1;
        order.dequeued = order.dequeued.wrapping_add(1);
        // SAFETY: the title passes room for one result.
        unsafe { out.write_unaligned(slot.result) };
        S_OK
    }

    /// `XApuGetResultCount`: the results that can be taken now.
    pub(super) fn result_count(&self, total: *mut u32) -> u32 {
        let mut order = lock(&self.shared.order);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(order.dequeued) };
        }
        if order.ready == 0 {
            self.asked_early(&mut order);
        }
        order.ready as u32
    }

    /// Waits until no job is under way, then ends the threads: before the connection's memory and event are given back.
    /// `false` where work was still under way after [`WAIT_AT_MOST`] (a thread that died or gets no core): said, the
    /// threads are left, and the caller is to give neither the memory nor the event back, for a thread may still write
    /// there.
    #[must_use]
    pub(super) fn close(self) -> bool {
        let shared = &self.shared;
        shared.closing.store(true, Ordering::Release);
        if shared.in_flight.load(Ordering::Acquire) != 0 {
            let began = Instant::now();
            let mut idle = lock(&shared.idle_lock);
            while shared.in_flight.load(Ordering::Acquire) != 0 {
                if began.elapsed() > WAIT_AT_MOST {
                    tracing::error!(
                        "{SWITCH}: connection {}: {} commands were still under way {WAIT_AT_MOST:?} after the disconnect: the connection's memory and event are not given back",
                        shared.number,
                        shared.in_flight.load(Ordering::Acquire)
                    );
                    // (A thread that comes to the end of its work after all then ends, and does not sleep until the
                    // title does.)
                    for queue in &shared.queues {
                        lock(&queue.jobs).closed = true;
                        queue.wake.notify_one();
                    }
                    return false;
                }
                // (With a limit: a wake-up between the look and the wait would else be missed.)
                idle = shared.idle.wait_timeout(idle, Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0;
            }
            tracing::info!("{SWITCH}: connection {}: disconnecting waited {:?} for the commands under way", shared.number, began.elapsed());
        }
        for queue in &shared.queues {
            lock(&queue.jobs).closed = true;
            queue.wake.notify_one();
        }
        for thread in self.threads {
            let _ = thread.join();
        }
        // (What the last line did not say.)
        say(shared, true);
        true
    }
}

/// A single caller waits on its own job, never on another stream or a
/// global result lock. Both parties drop the lock before touching Order.
#[derive(Default)]
struct External {
    state: Mutex<BufferState>,
    wake: Condvar,
}

#[derive(Default, PartialEq, Eq)]
enum BufferState {
    #[default]
    Pending,
    Revoked,
    Published,
}

impl External {
    fn wait(&self, began: Instant, limit: Duration) -> bool {
        let mut state = lock(&self.state);
        while *state == BufferState::Pending {
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                // The decoder either finished using the buffers before
                // we acquired the lock or must skip them from now on.
                *state = BufferState::Revoked;
                return false;
            }
            state = self.wake.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        *state == BufferState::Published
    }

    fn published(&self) {
        let mut state = lock(&self.state);
        if *state == BufferState::Pending {
            *state = BufferState::Published;
            drop(state);
            self.wake.notify_one();
        }
    }
}

/// If the caller timed out before this job got its turn, reject the job
/// before touching either buffer. Keep the guard through the last write.
fn with_buffers(permit: Option<&External>, run: impl FnOnce()) -> bool {
    let guard = permit.map(|permit| lock(&permit.state));
    if guard.as_deref().is_some_and(|state| *state != BufferState::Pending) {
        return false;
    }
    run();
    true
}

/// Reading processor time crosses the Metal bridge. Keep both probes
/// off the normal playback path and skip commands that do no decoding.
fn start_cpu(enabled: bool, work: &Work, probe: impl FnOnce() -> Option<u64>) -> Option<u64> {
    (enabled && matches!(work, Work::Process(_))).then(probe).flatten()
}

/// A decoding thread: the jobs of its queue, one after another, each with the float control word of who queued it.
fn work(shared: &Shared, index: usize, streams: usize) {
    super::super::priority::feed_thread("APU decoder");
    let measure_cpu = std::env::var("VICTORY_CPU_LOAD").as_deref() == Ok("1");
    let queue = &shared.queues[index];
    let mut decoders: Vec<Option<Opus>> = (0..streams).map(|_| None).collect();
    // (As long as any packet asks for: no memory is asked for between the control word and the decoding.)
    let mut pcm = vec![0.0; super::MAX_FRAMES * 2];
    loop {
        let job = {
            let mut jobs = lock(&queue.jobs);
            loop {
                if let Some(job) = jobs.list.pop_front() {
                    break job;
                }
                if jobs.closed {
                    return;
                }
                jobs.sleeping = true;
                jobs = queue.wake.wait(jobs).unwrap_or_else(|e| e.into_inner());
            }
        };
        let began = Instant::now();
        let cpu = start_cpu(measure_cpu, &job.work, victory_gpu::metal_thread_cpu_ns);
        let mut result = fresh(job.id);
        let stream = job.id.stream as usize;
        // (The lock of the connection's results is not held while this runs.)
        // (The control word last, for each command: the clock above loses it, `floats::Kept`.)
        let ran = catch_unwind(AssertUnwindSafe(|| {
            with_buffers(job.external.as_deref(), || {
                floats::restore(job.floats);
                run(&mut decoders[stream], &mut pcm, shared.options, job.work, &mut result);
            })
        }));
        if matches!(ran, Ok(false)) {
            result.error = E_INVALIDARG;
        } else if ran.is_err() {
            // A result that never came would hold every one behind it, and disconnecting, for ever.
            tracing::error!(stream, "{SWITCH}: a command failed within the decoder: its result says a bad packet");
            result.error = BAD_PACKET;
        }
        shared.counts.decode_ns.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if let Some(before) = cpu
            && let Some(after) = victory_gpu::metal_thread_cpu_ns()
        {
            shared.counts.decode_cpu_ns.fetch_add(after.saturating_sub(before), Ordering::Relaxed);
            shared.counts.decode_cpu_of.fetch_add(1, Ordering::Relaxed);
        }
        // (What the decoder wrote is written; only then is the result done.)
        done(shared, job.ticket, result);
        // Publication fills this slot, even if an earlier command still
        // keeps the game from dequeuing it. The caller can reclaim its
        // buffers now. Decoder failures follow the same handshake.
        if let Some(permit) = job.external {
            permit.published();
        }
        if shared.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 && shared.closing.load(Ordering::Acquire) {
            let _idle = lock(&shared.idle_lock);
            shared.idle.notify_all();
        }
        say(shared, false);
    }
}

/// What `XApuEnqueueCommand` does with a command without the switch, for the stream's `decoder`.
fn run(decoder: &mut Option<Opus>, pcm: &mut Vec<f32>, options: u32, work: Work, result: &mut ApuResult) {
    match work {
        Work::Activate { channels } => {
            tracing::debug!(stream = { result.id.stream }, channels, "Opus stream activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else {
                match Opus::new(channels as usize) {
                    Some(d) => {
                        *decoder = Some(d);
                        S_OK
                    }
                    None => E_INVALIDARG,
                }
            };
        }
        Work::Deactivate => *decoder = None,
        Work::Reset => {
            if let Some(d) = decoder {
                d.reset();
            }
        }
        Work::Notify => {}
        Work::Process(command) => match decoder {
            Some(d) => super::process(d, pcm, options, &command, result),
            None => result.error = INVALID_STREAM,
        },
        #[cfg(test)]
        Work::Floats => result.state_data = floats::get(),
        #[cfg(test)]
        Work::Count => {
            thread_local!(static RUN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
            result.state_data = RUN.with(|run| run.replace(run.get() + 1));
        }
    }
}

/// Puts `result` in its place and marks it done; the connection's event is set if a result whose command asked for
/// the signal can be taken now, that is, it and every one before it are done.
fn done(shared: &Shared, ticket: u64, result: ApuResult) {
    let (signal, asked) = {
        let mut order = lock(&shared.order);
        let at = (ticket - order.first) as usize;
        let (asked, queued) = (order.slots[at].asked, order.slots[at].queued);
        order.slots[at] = Slot { result, done: true, asked, queued };
        let mut signal = false;
        while order.ready < order.slots.len() && order.slots[order.ready].done {
            let now = &order.slots[order.ready];
            signal |= { now.result.id }.options & SIGNAL != 0;
            // From its queueing until it can be taken, which is later than its being done where an earlier result of
            // another thread's is still under way (Lada's review).
            let took = now.queued.elapsed();
            shared.counts.slowest_ns.fetch_max(took.as_nanos() as u64, Ordering::Relaxed);
            for (late, limit) in shared.counts.late.iter().zip(LATE) {
                if took > limit {
                    late.fetch_add(1, Ordering::Relaxed);
                }
            }
            order.ready += 1;
        }
        (signal, asked)
    };
    if signal && shared.event != 0 {
        // SAFETY: the connection's event, closed only after `Pool::close` has seen every job done.
        unsafe { SetEvent(shared.event as HANDLE) };
    }
    // The title had asked for this result before it was done: how long it was kept waiting since.
    if let Some(asked) = asked {
        let waited = asked.elapsed().as_nanos() as u64;
        shared.counts.asked_wait_ns.fetch_add(waited, Ordering::Relaxed);
        shared.counts.asked_longest_ns.fetch_max(waited, Ordering::Relaxed);
    }
}

/// The line: every five seconds in which something was handed on, and once more (`last`) as the connection ends, for
/// what was not yet said. Nothing is counted away while there is nothing to say.
fn say(shared: &Shared, last: bool) {
    let Ok(mut said) = shared.said.try_lock() else { return };
    let since = said.elapsed();
    let counts = &shared.counts;
    if !(last || since >= LINE_EVERY) || counts.handed_on.load(Ordering::Relaxed) == 0 {
        return;
    }
    *said = Instant::now();
    let take = |count: &AtomicU64| count.swap(0, Ordering::Relaxed);
    let ms = |ns: u64| ns as f64 / 1e6;
    let handed_on = take(&counts.handed_on);
    let (cpu, cpu_of) = (take(&counts.decode_cpu_ns), take(&counts.decode_cpu_of));
    let processor = match cpu_of {
        0 => "their processor time is not known here".to_owned(),
        n => format!("{:.1} ms of processor time for {n} Process commands", ms(cpu)),
    };
    tracing::info!(
        "{SWITCH}: connection {}, in {:.1} s: {handed_on} commands went to {} threads; the thread that queued them spent {:.1} ms on it by the clock; decoding took {:.1} ms by the clock, {processor}; the longest queue {}; from queueing until the result could be taken {:.2} ms at most, {} over 2 ms, {} over 5.33 ms; {} results were asked for before they were done and came {:.1} ms later together, {:.2} ms at most; {} commands had a place outside the connection's memory",
        shared.number,
        since.as_secs_f64(),
        shared.queues.len(),
        ms(take(&counts.queueing_ns)),
        ms(take(&counts.decode_ns)),
        counts.longest.swap(0, Ordering::Relaxed),
        ms(take(&counts.slowest_ns)),
        take(&counts.late[0]),
        take(&counts.late[1]),
        take(&counts.asked_early),
        ms(take(&counts.asked_wait_ns)),
        ms(take(&counts.asked_longest_ns)),
        take(&counts.outside),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_buffers_are_locked_until_consumed_or_revoked() {
        let gate = External::default();
        assert!(with_buffers(Some(&gate), || assert!(gate.state.try_lock().is_err())));
        assert!(!gate.wait(Instant::now(), Duration::ZERO));
        assert!(!with_buffers(Some(&gate), || panic!("used after timeout")));
        gate.published();
        assert!(!gate.wait(Instant::now(), Duration::ZERO));
        assert!(with_buffers(None, || {}));
    }

    #[test]
    fn external_publication_survives_early_wake_and_decoder_panic() {
        let gate = External::default();
        let failed = catch_unwind(|| with_buffers(Some(&gate), || panic!("decoder")));
        assert!(failed.is_err());
        gate.published();
        assert!(gate.wait(Instant::now(), Duration::ZERO));
        assert!(!with_buffers(Some(&gate), || panic!("used after publication")));
    }

    fn packet(id: CommandId, byte: &u8) -> Work {
        Work::Process(Process {
            id,
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 1,
            input_length: 1,
            input: byte,
            output_length: 0,
            output: std::ptr::null_mut(),
        })
    }

    #[test]
    fn external_completion_publishes_its_slot_without_reordering_other_streams() {
        let pool = Pool::new(2, 2, std::ptr::null_mut(), 0, 2, (0, 0)).unwrap();
        let first = CommandId { kind: 0, stream: 0, sequence: 1, options: 0, context: 0 };
        let second = CommandId { stream: 1, sequence: 2, ..first };
        // Hold an earlier result back until the external job returns.
        {
            let mut order = lock(&pool.shared.order);
            order.slots.push_back(Slot { result: fresh(first), done: false, asked: None, queued: Instant::now() });
            order.queued[0] = 1;
            order.commands = 1;
        }
        let byte = 42;
        assert_eq!(pool.enqueue(second, Some(packet(second, &byte)), std::ptr::null_mut()), S_OK);
        assert_eq!(pool.shared.counts.outside.load(Ordering::Relaxed), 1);
        assert!(lock(&pool.shared.order).slots[1].done);
        assert_eq!(pool.result_count(std::ptr::null_mut()), 0);
        done(&pool.shared, 0, fresh(first));
        assert_eq!(pool.result_count(std::ptr::null_mut()), 2);
        let mut result = fresh(first);
        assert_eq!(pool.dequeue(&mut result), S_OK);
        assert_eq!({ result.id.sequence }, 1);
        assert_eq!(pool.dequeue(&mut result), S_OK);
        assert_eq!({ result.id.sequence }, 2);
        assert_eq!({ result.error }, INVALID_STREAM);
        assert!(pool.close());
    }

    #[test]
    fn cpu_probe_only_runs_for_profiled_process_commands() {
        let id = CommandId { kind: 0, stream: 0, sequence: 1, options: 0, context: 0 };
        let command = packet(id, &42);
        assert_eq!(start_cpu(false, &command, || panic!("profiling off")), None);
        assert_eq!(start_cpu(true, &Work::Notify, || panic!("no decode")), None);
        assert_eq!(start_cpu(true, &command, || Some(12)), Some(12));
        assert_eq!(start_cpu(true, &command, || None), None);
    }

    #[test]
    fn the_switch_is_a_number_of_threads() {
        for off in [None, Some(""), Some(" "), Some("0")] {
            assert_eq!(threads_of(off), Ok(0), "{off:?}");
        }
        assert_eq!([threads_of(Some("1")), threads_of(Some(" 2 ")), threads_of(Some("4"))], [Ok(1), Ok(2), Ok(4)]);
        for bad in ["5", "-1", "two", "1.5"] {
            assert_eq!(threads_of(Some(bad)), Err(()), "{bad}");
        }
    }

    #[test]
    fn a_place_is_in_the_connections_memory_or_is_none() {
        let memory = (0x1000, 0x2000);
        for (at, length, inside) in [(0x1000, 0x1000, true), (0x1fff, 1, true), (0x1fff, 2, false), (0xfff, 1, false), (0x2000, 1, false), (0, 99, true), (0x5000, 0, true), (usize::MAX, 2, false)] {
            assert_eq!(within(memory, at, length), inside, "{at:#x} {length}");
        }
    }
}
