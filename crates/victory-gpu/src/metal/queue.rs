//! mac: the title's queues on Metal (`VICTORY_GPU=metal`).
//!
//! What the title submits is held per queue in order, behind the memory
//! values its segments wait for (`crate::hold`, as on the D3D12 path).
//! What may run is submitted to the one Metal queue at once, a command
//! buffer per segment, with no CPU wait: the title's work runs while it
//! records the next. Each submission owes, once the GPU has run it, its
//! segments' bottom-of-pipe writes and query values, and the fence Signals
//! queued behind it; a thread of ours waits for each serial in turn and pays
//! what it owes, then runs what that let run ([`completion`]). Every
//! submission goes to the same Metal queue, so a serial is run after every
//! smaller one: a Signal behind anything submitted is owed at the last
//! serial submitted.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::hold::{Held, Item, World};
use crate::list::metal::Segment;
use crate::object::This;
use crate::queue::Written;

/// What a serial owes once the GPU has run it.
#[derive(Default)]
struct Owed {
    serial: u64,
    writes: Vec<(u64, Written, usize)>,
    signals: Vec<(usize, u64)>,
    /// IDs in [`PENDING`] cleared once `pay` has written `writes` and `signals`.
    pending_ids: Vec<u64>,
    /// The segments, kept until then (their streams' argument bytes and
    /// textures).
    segments: Vec<Arc<Segment>>,
    /// Wraps resolved anew at submission time, pinned until the GPU finishes.
    pins: super::memory::Pins,
    /// Staging memory of texture uploads.
    staging: Vec<super::texture::Staging>,
}

/// Bottom-of-pipe writes and fence signals already submitted to Metal's single
/// FIFO command queue but not yet paid to CPU memory / `crate::fence`.
/// Visible only to `pump()`'s GPU-to-GPU dependency checks so dependent work
/// streams onto the GPU without waiting for a CPU completion round-trip.
struct PendingEntry {
    id: u64,
    writes: Vec<(u64, Written, usize)>,
    signals: Vec<(usize, u64)>,
}

static NEXT_PENDING_ID: AtomicU64 = AtomicU64::new(1);
static PENDING: Mutex<VecDeque<PendingEntry>> = Mutex::new(VecDeque::new());

fn record_pending(writes: Vec<(u64, Written, usize)>, signals: Vec<(usize, u64)>) -> u64 {
    let id = NEXT_PENDING_ID.fetch_add(1, Ordering::Relaxed);
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push_back(PendingEntry { id, writes, signals });
    id
}

fn finish_pending(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.retain(|e| !ids.contains(&e.id));
}

fn pending_leaves_check(wait: &crate::hold::ValueWait) -> Option<Option<bool>> {
    let p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for e in p.iter().rev() {
        if let Some(&(at, what, bytes)) = e.writes.iter().rev().find(|&&(at, _, n)| wait.reads(at, n as u64)) {
            return Some(match what {
                Written::Value(v) if at == wait.address && bytes >= usize::from(wait.bytes) => wait.holds_for(v),
                _ => None,
            });
        }
    }
    None
}

fn pending_fence_value(f: usize) -> u64 {
    let mut v = crate::fence::value(f as This);
    let p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for e in p.iter() {
        for &(pf, pv) in &e.signals {
            if pf == f && pv > v {
                v = pv;
            }
        }
    }
    v
}

struct State {
    /// The frame whose viewed textures were brought up to date.
    refreshed: u64,
    held: Held<Arc<Segment>>,
}

/// Jobs handed from `execute` / `pump` / `upload_viewed` / `signal` to the
/// dedicated Metal submit worker in strict FIFO submission order.
enum SubmitJob {
    Batch {
        seq: u64,
        words: Vec<u64>,
        keep_bytes: Vec<Vec<u128>>,
        owed: Owed,
    },
    Uploads {
        seq: u64,
        stream: super::Stream,
        staging: Vec<super::texture::Staging>,
    },
    Signal {
        fence: usize,
        value: u64,
        pending_id: u64,
    },
    Present {
        frame: u64,
        size: Option<(u32, u32)>,
        texture: Option<Arc<super::texture::MetalTexture>>,
        overlay: Option<Arc<super::texture::MetalTexture>>,
    },
    Sync(Arc<(Mutex<bool>, Condvar)>),
}

/// Lock-free submission token tracking so deferred unmaps (`memory::unwrap_deferred`)
/// capture an exact FIFO ordering token without stalling on `flush_submits()`.
static ENQUEUED_SEQ: AtomicU64 = AtomicU64::new(0);
static COMMITTED_SEQ: AtomicU64 = AtomicU64::new(0);
static FINISHED_SEQ: AtomicU64 = AtomicU64::new(0);
static COMMITTED_MAP: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());

fn record_committed_token(seq: u64, serial: u64) {
    if seq == 0 {
        return;
    }
    COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner()).push_back((seq, serial));
    COMMITTED_SEQ.fetch_max(seq, Ordering::Release);
}

/// Advances [`FINISHED_SEQ`] for all committed submission tokens whose Metal
/// command buffer serial has completed on the GPU.
pub(crate) fn advance_finished_tokens() {
    let Some(m) = super::metal() else { return };
    let done = m.completed();
    let mut advanced = 0u64;
    {
        let mut map = COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner());
        while map.front().is_some_and(|&(_, serial)| serial <= done) {
            if let Some((seq, _)) = map.pop_front() {
                advanced = advanced.max(seq);
            }
        }
    }
    if advanced != 0 && FINISHED_SEQ.fetch_max(advanced, Ordering::Release) < advanced {
        crate::crash_trail::note(crate::crash_trail::Kind::Finished, advanced, 0, 0, 0);
    }
}

/// mac: submissions queued and not known to have run (`crate::crash_trail`).
pub(crate) fn on_their_way() -> u32 {
    advance_finished_tokens();
    let ahead = pending_token().saturating_sub(FINISHED_SEQ.load(Ordering::Acquire));
    u32::try_from(ahead).unwrap_or(u32::MAX)
}

/// Monotonic token covering every GPU submission enqueued so far (zero locks/stalls).
pub(crate) fn pending_token() -> u64 {
    ENQUEUED_SEQ.load(Ordering::Acquire)
}

/// Whether all GPU work covered by `token` has completed on the GPU.
pub(crate) fn token_finished(token: u64) -> bool {
    if token == 0 || FINISHED_SEQ.load(Ordering::Acquire) >= token {
        return true;
    }
    advance_finished_tokens();
    FINISHED_SEQ.load(Ordering::Acquire) >= token
}

/// Resolves `token` to the Metal command-buffer serial that must complete before
/// all work up to `token` is done, flushing the submit queue only if `token` has
/// not yet been committed. Returns `None` if already finished.
pub(crate) fn serial_for_token(token: u64) -> Option<u64> {
    if token_finished(token) {
        return None;
    }
    if COMMITTED_SEQ.load(Ordering::Acquire) < token {
        flush_submits();
    }
    if token_finished(token) {
        return None;
    }
    let map = COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner());
    map.iter().find(|&&(seq, _)| seq >= token).map(|&(_, serial)| serial)
}

struct CompletionState {
    /// By serial, in order.
    owed: VecDeque<(u64, Owed)>,
    last: u64,
    /// Entries taken from `owed` whose payment is not over ([`settle`]).
    paying: usize,
}

/// Held while what finished serials owe is paid, so that it is paid in their
/// order whichever threads look ([`settle`]). Taken before [`COMPLETION`];
/// nothing paid under it takes a lock of this queue but that and [`PENDING`].
static PAYING: Mutex<()> = Mutex::new(());

static STATE: Mutex<State> = Mutex::new(State { refreshed: u64::MAX, held: Held::new() });
static SUBMIT: Mutex<VecDeque<SubmitJob>> = Mutex::new(VecDeque::new());
static SUBMIT_CV: Condvar = Condvar::new();
static PENDING_PRESENTS: Mutex<u64> = Mutex::new(0);
static PRESENT_CV: Condvar = Condvar::new();
static COMPLETION: Mutex<CompletionState> = Mutex::new(CompletionState { owed: VecDeque::new(), last: 0, paying: 0 });
/// Wakes the completion thread when something is owed.
static OWING: Condvar = Condvar::new();
static STREAM_ERRORS: AtomicU64 = AtomicU64::new(0);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// At a present of frame `frame` (called on `victory metal submit` or after
/// `flush_submits`, so all prior submissions are already committed): reaps
/// finished deferred frees.
fn note_present_on_submit(frame: u64) {
    if super::metal().is_none() {
        return;
    }
    let last = COMPLETION.lock().unwrap_or_else(|e| e.into_inner()).last;
    super::memory::reap(frame, last);
}

/// Enqueues a present onto the async Metal submit worker so `PresentX` never
/// stalls the title's render thread waiting for command-buffer encoding or
/// drawable acquisition; runs synchronously only when attaching or refitting
/// the window layer (`macdrv->on_main_thread`) and caps async presents at 1.
pub(crate) fn present(
    frame: u64,
    size: Option<(u32, u32)>,
    texture: Option<Arc<super::texture::MetalTexture>>,
    overlay: Option<Arc<super::texture::MetalTexture>>,
) {
    // mac: the auto-exposure's step (`VICTORY_EXPOSURE_REALTIME`).
    crate::exposure_rate::presented();
    let Some(m) = super::metal() else {
        return;
    };
    // mac (`VICTORY_METAL_BG_REFRESH=1`): the next frame's look through the
    // viewed textures begins now, beside the title's work up to its next
    // submission (`upload_viewed` takes it).
    super::texture::background::start(crate::frame::current() + 1);
    if !m.has_layer() || frame.is_multiple_of(super::REFIT) {
        let flushed = std::time::Instant::now();
        flush_submits();
        super::waits::add(super::waits::Wait::RefitFlush, flushed.elapsed());
        note_present_on_submit(frame);
        let tex_h = texture.as_ref().map_or(0, |t| t.handle);
        let ov_h = overlay.as_ref().map_or(0, |t| t.handle);
        m.present(frame, size, tex_h, ov_h);
        return;
    }
    {
        let queued = std::time::Instant::now();
        let mut pending = PENDING_PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
        while *pending >= 1 {
            pending = PRESENT_CV.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
        *pending += 1;
        drop(pending);
        super::waits::add(super::waits::Wait::PresentQueue, queued.elapsed());
    }
    enqueue_submit(SubmitJob::Present { frame, size, texture, overlay });
}

/// Diagnostic (`VICTORY_METAL_SYNC=1`, off by default): each submission
/// waits until the GPU ran it, so the GPU never lags the title.
fn sync() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_METAL_SYNC"))
}

/// A memory value the title's waits read.
fn read(address: u64, bytes: u8) -> Option<u64> {
    let mut b = [0u8; 8];
    crate::host::read_into(address as *const u8, &mut b[..usize::from(bytes)]).then(|| u64::from_le_bytes(b))
}

fn enqueue_submit(mut job: SubmitJob) {
    workers();
    let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
    match &mut job {
        SubmitJob::Batch { seq, .. } | SubmitJob::Uploads { seq, .. } => {
            *seq = ENQUEUED_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
            crate::crash_trail::note(crate::crash_trail::Kind::Submit, *seq, 0, 0, 0);
        }
        _ => {}
    }
    q.push_back(job);
    SUBMIT_CV.notify_one();
}

/// Waits until all queued submissions have been committed to the Metal command queue.
pub(crate) fn flush_submits() {
    if super::metal().is_none() {
        return;
    }
    workers();
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(SubmitJob::Sync(pair.clone()));
        SUBMIT_CV.notify_one();
    }
    let (lock, cv) = &*pair;
    let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !*done {
        done = cv.wait(done).unwrap_or_else(|e| e.into_inner());
    }
}

/// Pays what every finished serial owes, in their order; returns whether
/// anything was finished.
fn complete() -> bool {
    let Some(m) = super::metal() else { return false };
    advance_finished_tokens();
    settle(&PAYING, &COMPLETION, || m.completed(), pay)
}

/// Pays the entries of `completion` up to the serial `done` gives, oldest
/// first, one thread at a time under `paying`: a thread that takes later ones
/// pays them after those another took before it, so that the title is never
/// told of a later submission before an earlier one's copies have landed.
/// What they held is let go after that lock. Whether there were any.
fn settle(paying: &Mutex<()>, completion: &Mutex<CompletionState>, done: impl Fn() -> u64, pay: impl Fn(&mut Owed)) -> bool {
    let state = || completion.lock().unwrap_or_else(|e| e.into_inner());
    let due = |c: &CompletionState, done: u64| c.owed.front().is_some_and(|(serial, _)| *serial <= done);
    // (Nothing of ours to pay: another thread's payment is not waited for.)
    let now = done();
    if !due(&state(), now) {
        return false;
    }
    let mut finished: Vec<Owed> = Vec::new();
    {
        let _paying = paying.lock().unwrap_or_else(|e| e.into_inner());
        let now = done();
        {
            let mut c = state();
            while due(&c, now) {
                finished.push(c.owed.pop_front().unwrap().1);
            }
            c.paying = finished.len();
        }
        finished.iter_mut().for_each(pay);
        state().paying = 0;
    }
    !finished.is_empty()
}

fn pay(owed: &mut Owed) {
    let mut texbacks = Vec::new();
    for seg in &owed.segments {
        seg.finish_downloads();
        texbacks.extend_from_slice(&seg.texbacks);
    }
    if !texbacks.is_empty() {
        crate::texback::land_all_metal(&texbacks);
    }
    for (address, what, bytes) in std::mem::take(&mut owed.writes) {
        crate::crash_trail::note(crate::crash_trail::Kind::BackValue, address, bytes as u64, 0, 0);
        what.write(address as *mut u8, bytes);
    }
    for (fence, value) in std::mem::take(&mut owed.signals) {
        crate::fence::set(fence as This, value);
    }
    finish_pending(&owed.pending_ids);
}

/// Runs what may run, queueing ready batches to the async Metal submit worker.
fn pump(s: &mut State) {
    if super::metal().is_none() {
        return;
    }
    let State { held, .. } = s;
    let fence = |f: usize| pending_fence_value(f);
    let submit_chunk = |items: Vec<(Arc<Segment>, bool)>| {
        let mut batch_words: Vec<u64> = Vec::new();
        let mut keep_bytes: Vec<Vec<u128>> = Vec::new();
        let mut o = Owed::default();
        let mut any_commands = false;
        let mut pending_barrier = false;
        // Hold `BUILDING.read()` across `move_epoch` / address resolution AND
        // `enqueue_submit` so any concurrent `unwrap_deferred` (which takes
        // `BUILDING.write()` before sampling `pending_token()`) is guaranteed to
        // capture a token >= this batch's `seq`.
        let _building = super::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
        // mac: how long it is held shared here (`crate::mirror_cover`, log only).
        let _held = crate::mirror_cover::SharedHold::begin(crate::mirror_cover::Shared::Submission);
        for (segment, need_barrier) in items {
            o.writes.extend_from_slice(&segment.after);
            let has_commands = !segment.stream.is_empty();
            if step_barrier(any_commands, &mut pending_barrier, need_barrier, has_commands) {
                batch_words.push(super::Stream::BARRIER_WORD);
            }
            if has_commands {
                // Depth/stencil textures with compute-writable twins: bring the side
                // this segment's first use needs up to date in submission order.
                let mut prelude = super::Stream::default();
                for u in &segment.twin_uses {
                    let Some(newer) = u.depth.twin_newer() else { continue };
                    let (to_depth, after) =
                        crate::list::metal::twin_submitted(u.first, u.late, u.last, newer.load(Ordering::Relaxed));
                    newer.store(after, Ordering::Relaxed);
                    if let Some(to_depth) = to_depth {
                        u.depth.record_twin_sync(to_depth, &mut prelude);
                    }
                }
                // mac (`VICTORY_METAL_CPU_PICTURES=1`): and the pictures the title's
                // processor draws for its programs, as the memory holds them now.
                if !segment.pictures.is_empty() {
                    o.staging.extend(super::texture::refresh_for_list(&segment.pictures, &mut prelude));
                }
                if !prelude.is_empty() {
                    batch_words.extend_from_slice(prelude.sealed());
                }
                // The title addresses it names, where they are mapped now;
                // skip re-resolution when no active mapping changed since recording
                // (segment.pins already holds every wrap resolved at recording time).
                let resolved = if segment.move_epoch != 0
                    && !segment.pins.had_miss
                    && segment.move_epoch == super::memory::move_epoch()
                {
                    None
                } else {
                    let (res, resolved_pins) = super::memory::collecting(|| {
                        segment.stream.resolved(|va, len, root_view| {
                            if root_view { super::memory::resolve_root_view(va) } else { super::memory::resolve(va, len) }
                        })
                    });
                    o.pins.extend_from(resolved_pins);
                    res
                };
                segment.expand_rects();
                if let Some((w, b)) = resolved {
                    batch_words.extend_from_slice(&w);
                    keep_bytes.push(b);
                } else {
                    batch_words.extend_from_slice(segment.stream.words());
                }
                any_commands = true;
            }
            o.segments.push(segment);
        }
        if !o.writes.is_empty() {
            let pid = record_pending(o.writes.clone(), Vec::new());
            o.pending_ids.push(pid);
        }
        if super::queue_stats::on() {
            super::queue_stats::command_buffer();
        }
        if crate::crash_trail::on() {
            let token = pending_token() + 1;
            o.segments.iter().for_each(|s| s.trail_writes(token));
        }
        enqueue_submit(SubmitJob::Batch { seq: 0, words: batch_words, keep_bytes, owed: o });
    };
    // Stream large batches as reasonably-sized command buffers: first chunk
    // smaller so the GPU wakes up in < 0.7 ms while `victory metal submit`
    // encodes the rest in parallel, without over-splitting into tiny CBs.
    let submit_batch = |items: Vec<(Arc<Segment>, bool)>| {
        const FIRST_MAX_SEGS: usize = 16;
        const FIRST_MAX_WORDS: usize = 20_000;
        const NEXT_MAX_SEGS: usize = 48;
        const NEXT_MAX_WORDS: usize = 56_000;
        let mut chunk: Vec<(Arc<Segment>, bool)> = Vec::new();
        let mut non_empty = 0usize;
        let mut words = 0usize;
        let mut first = true;
        for (seg, barrier) in items {
            let w = seg.stream.words().len();
            let (max_segs, max_words) = if first { (FIRST_MAX_SEGS, FIRST_MAX_WORDS) } else { (NEXT_MAX_SEGS, NEXT_MAX_WORDS) };
            if w > 0 && non_empty > 0 && (non_empty >= max_segs || words + w > max_words) {
                submit_chunk(std::mem::take(&mut chunk));
                non_empty = 0;
                words = 0;
                first = false;
            }
            if w > 0 {
                non_empty += 1;
                words += w;
            }
            chunk.push((seg, barrier));
        }
        if !chunk.is_empty() {
            submit_chunk(chunk);
        }
    };
    let mut run = |queue: usize, segments: Vec<Arc<Segment>>| {
        if super::queue_stats::on() {
            super::queue_stats::piece(Some(crate::queue::kind(queue)));
        }
        submit_batch(segments.into_iter().map(|s| (s, false)).collect());
    };
    let mut run_joined = |queue: Option<usize>, segments: Vec<(Arc<Segment>, bool)>| {
        if super::queue_stats::on() {
            super::queue_stats::piece(queue.map(crate::queue::kind));
        }
        submit_batch(segments);
    };
    let leaves = |s: &Arc<Segment>, wait: &crate::hold::ValueWait| -> Option<Option<bool>> {
        let &(at, what, bytes) = s.after.iter().rev().find(|&&(at, _, n)| wait.reads(at, n as u64))?;
        Some(match what {
            Written::Value(v) if at == wait.address && bytes >= usize::from(wait.bytes) => wait.holds_for(v),
            _ => None,
        })
    };
    let cap = crate::hold::joined::cap();
    let can_join = |piece: &[(Arc<Segment>, bool)], _next: &Arc<Segment>| piece.len() < cap;
    let mut signal = |f: usize, value: u64| {
        let pending_id = record_pending(Vec::new(), vec![(f, value)]);
        enqueue_submit(SubmitJob::Signal { fence: f, value, pending_id });
    };
    // Bottom-of-pipe writes come only from finished serials: test again
    // after paying them.
    let mut finished = |_: &[crate::hold::ValueWait], _: &[&Arc<Segment>]| false;
    held.pump(&mut World {
        read: &read,
        fence: &fence,
        run: &mut run,
        signal: &mut signal,
        owed: &mut finished,
        ahead: false,
        met_ahead: &|_| false,
        joining: Some(crate::hold::Joining {
            leaves: &leaves,
            pending_leaves: Some(&pending_leaves_check),
            can_join: &can_join,
            run: &mut run_joined,
        }),
    });
}

/// Adds `o` to what `serial` owes (after what it owes already).
fn owe(owed: &mut VecDeque<(u64, Owed)>, serial: u64, o: Owed) {
    match owed.back_mut() {
        Some((s, last)) if *s == serial => {
            last.writes.extend(o.writes);
            last.signals.extend(o.signals);
            last.pending_ids.extend(o.pending_ids);
            last.segments.extend(o.segments);
            last.pins.extend_from(o.pins);
            last.staging.extend(o.staging);
        }
        _ => owed.push_back((serial, o)),
    }
}

/// `ExecuteCommandLists` on queue `queue`: the lists' segments, held in
/// order behind their waits, then what may run.
pub(crate) fn execute(queue: This, lists: &[This]) {
    // mac: one begun while another runs is counted (`VICTORY_MIRROR_PUT_OFF=1`).
    let _executing = crate::put_off::Executing::enter();
    // mac: a probe of the frame's path (`VICTORY_DEBUG_DELAY_US`; one load without it).
    crate::debug_delay::here(crate::debug_delay::Place::Execute);
    crate::debug_delay::report();
    // mac: slots mirrored while recording and the waits for BUILDING (`VICTORY_MIRROR_COVER=1`).
    crate::mirror_cover::report();
    // mac: slots put off from recording to the heap sync (`VICTORY_MIRROR_PUT_OFF=1`).
    crate::put_off::report();
    workers();
    // mac (`VICTORY_METAL_SEND_REPORT=1`, log only): whether the GPU has
    // nothing of ours to run while this submission is prepared.
    let gpu_idle = || token_finished(pending_token());
    let mut report = super::send_report::begin(gpu_idle);
    // Notify `watch` of any title-memory pages shaders wrote via the page table
    // so tracked descriptor heaps and textures refresh before this submission.
    super::pages::drain_bitmap();
    // What the title wrote into its heaps as bytes, before the lists that
    // index them run (as the D3D12 path syncs before each submission).
    let synced = std::time::Instant::now();
    crate::descriptor::sync_heaps();
    let synced = synced.elapsed();
    super::waits::add(super::waits::Wait::HeapSync, synced);
    crate::mirror_cover::heap_synced(synced);
    if let Some(r) = &mut report {
        r.synced();
    }
    upload_viewed(queue);
    if let Some(r) = &mut report {
        r.uploaded();
    }
    complete();
    let segments: Vec<Arc<Segment>> = lists.iter().flat_map(|&list| crate::list::metal::segments(list)).collect();
    // mac (`VICTORY_METAL_QUEUE_STATS=1`): what each queue type executes.
    if super::queue_stats::on() {
        let kind = crate::queue::kind(queue as usize);
        super::queue_stats::executed(kind, lists.len(), segments.iter().map(|s| s.stream.words()));
    }
    let mut s = state();
    for segment in segments {
        let waits = segment.waits.clone();
        s.held.push(queue as usize, Item::Segment(segment, waits));
    }
    if let Some(r) = report {
        r.done(gpu_idle);
    }
    pump(&mut s);
}

/// CPU time in [`upload_viewed`] (ns).
static UPLOAD_NS: AtomicU64 = AtomicU64::new(0);

/// The CPU time spent bringing viewed textures up to date since the last call.
pub(crate) fn take_upload_ns() -> u64 {
    UPLOAD_NS.swap(0, Ordering::Relaxed)
}

/// Held from taking the slots' late entries to having their stream queued: a
/// second submission's entries follow them, and its lists, which may read
/// those slots, wait while another thread has them. The first lock a
/// submission takes; nobody who holds another takes it.
pub(crate) fn hold_late() -> std::sync::MutexGuard<'static, ()> {
    static LATE: Mutex<()> = Mutex::new(());
    LATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`hold_late`] for a test that takes the late entries and submits them
/// itself, not through the worker: once what the worker has is submitted, or
/// the test's would run before other tests' older entries there.
#[cfg(test)]
pub(crate) fn hold_late_alone() -> std::sync::MutexGuard<'static, ()> {
    let held = hold_late();
    flush_submits();
    held
}

/// Once a frame, before the frame's first submission and outside the
/// queues' lock: the uploads the textures heaps view need, submitted first.
/// On later submissions in the same frame, also uploads any newly bound
/// untried CPU-fed textures so mid-frame `sync_heaps` does not leave them
/// blank for a frame.
fn upload_viewed(queue: This) {
    let frame = crate::frame::current();
    // mac (`VICTORY_METAL_BG_REFRESH=1`): the look begun at the last present
    // (`texture::background`), waited for if it still runs. Its uploads go
    // first, before any look of this thread's and before the submission.
    // Taken by whichever submission comes first after it, a later one of the
    // presented frame too: what it recorded is never held back. The wait is
    // part of `upload_ms`, as the look it stands for was.
    let started = std::time::Instant::now();
    use super::texture::background::{self, Taken};
    let first_scene = super::texture::order_first_scene(frame);
    let background = background::take();
    // mac (`VICTORY_METAL_BG_NO_WAIT=1`): a look left running stands for the
    // frame's whole look all the same; a later submission takes it.
    let taken = !matches!(background, Taken::None);
    if let Taken::Uploads(stream, staging) = background {
        UPLOAD_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if !stream.is_empty() {
            enqueue_submit(SubmitJob::Uploads { seq: 0, stream, staging });
        }
    }
    let full = {
        let mut s = state();
        if s.refreshed == frame {
            false
        } else {
            s.refreshed = frame;
            true
        }
    };
    // The background look stands for the frame's whole look; the textures
    // bound since it began are looked at here, as on a later submission.
    let full = full && !taken;
    // Slots' late entries (`crate::descriptor::metal::take_late`) go in front
    // of this submission's lists.
    // So do the mip handles' uploads, copies and exchanges
    // (`super::mipcard::drain`), whose order and place in a stream are the
    // same question: held from taking them to queueing them.
    if crate::mips::on() {
        super::mipcard::tick();
    }
    let probe = first_scene.is_some() && super::texture::blank_pending(frame) && crate::queue::kind(queue as usize) == 0;
    let late = (crate::descriptor::metal::late_pending() || super::mipcard::pending()).then(hold_late);
    if !full && !probe && late.is_none() && !super::texture::has_untried() {
        return;
    }
    if super::metal().is_none() {
        return;
    }
    let started = std::time::Instant::now();
    let mut uploads = super::Stream::default();
    let mut staging = if full {
        super::texture::refresh_viewed(frame, &mut uploads)
    } else {
        let staging = super::texture::refresh_untried(frame, &mut uploads);
        // mac: the longest single later look of the window (the upload split's line).
        super::upload_stats::longest(super::upload_stats::C::WorstUntriedNs, started.elapsed().as_nanos() as u64);
        staging
    };
    let mut refreshed = false;
    if probe && let Some(ordered) = first_scene.as_ref()
        && let Some(t) = super::texture::written_blank(frame, ordered)
        && let Some(mut data) = t.refresh_now(frame, &mut uploads)
    {
        data.remember_first_write(&t);
        staging.push(data);
        refreshed = true;
    }
    UPLOAD_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    // mac (`VICTORY_METAL_BG_NO_WAIT=1`): a look left running that has ended
    // meanwhile took its pages before this thread's later look took any of
    // the same textures (`texture::background::wait_if_shared`): its uploads
    // go first.
    if background::no_wait()
        && let Some((stream, staging)) = background::take_done()
        && !stream.is_empty()
    {
        enqueue_submit(SubmitJob::Uploads { seq: 0, stream, staging });
    }
    let taken = late.as_ref().map(|_| {
        let (handles, drained) = super::mipcard::drain(&mut uploads);
        staging.extend(handles);
        let (entries, taken) = crate::descriptor::metal::take_late(&mut uploads);
        staging.extend(entries);
        (drained, taken)
    });
    if !uploads.is_empty() {
        enqueue_submit(SubmitJob::Uploads { seq: 0, stream: uploads, staging });
        if refreshed {
            super::texture::blank_queued(frame);
        }
    }
    if let Some((drained, taken)) = taken {
        super::mipcard::drained(drained);
        crate::descriptor::metal::late_queued(taken);
    }
}

/// A queue's `Signal`: behind what the queue holds, else once what was
/// submitted has run.
pub(crate) fn signal(queue: This, fence: This, value: u64) {
    if super::queue_stats::on() {
        super::queue_stats::signal(crate::queue::kind(queue as usize));
    }
    workers();
    complete();
    let mut s = state();
    if s.held.holds_work(queue as usize) {
        crate::fence::keep(fence);
        s.held.push(queue as usize, Item::Signal(fence as usize, value));
        pump(&mut s);
    } else {
        let pending_id = record_pending(Vec::new(), vec![(fence as usize, value)]);
        enqueue_submit(SubmitJob::Signal { fence: fence as usize, value, pending_id });
    }
}

/// A queue's fence `Wait`: the queue's later work waits for the value.
pub(crate) fn wait(queue: This, fence: This, value: u64) {
    let met = crate::fence::value(fence) >= value;
    if super::queue_stats::on() {
        super::queue_stats::wait(crate::queue::kind(queue as usize), !met);
    }
    if met {
        return;
    }
    complete();
    let mut s = state();
    s.held.push(queue as usize, Item::FenceWait(fence as usize, value));
    pump(&mut s);
}

/// Runs what may run now (PresentX, a fence read).
pub(crate) fn run_ready() {
    complete();
    let mut s = state();
    pump(&mut s);
}

/// `VICTORY_METAL_HIGH_PRIORITY`: `1` runs the submit and completion workers
/// at Wine's `THREAD_PRIORITY_HIGHEST`; `2` also the global pool that detiles
/// textures inside the title's submission (one thread a CPU, more than the
/// performance cores). On Apple silicon a Wine thread's core kind follows its
/// Mach priority (a QoS class is refused with EPERM). Off (0) by default.
fn priority_level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = std::env::var("VICTORY_METAL_HIGH_PRIORITY").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0).min(2);
        if level > 0 {
            tracing::info!(level, "metal: submit and completion threads (2: and the texture pool) at THREAD_PRIORITY_HIGHEST (VICTORY_METAL_HIGH_PRIORITY)");
        }
        level
    })
}

fn high_priority() -> bool {
    priority_level() > 0
}

/// Raises the calling thread to `THREAD_PRIORITY_HIGHEST` when [`high_priority`].
fn raise_priority() {
    if high_priority() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        // SAFETY: a plain call on our own thread.
        let ok = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        if ok == 0 {
            tracing::warn!("metal: SetThreadPriority(THREAD_PRIORITY_HIGHEST) failed");
        }
    }
}

/// Starts, once, the dedicated Metal submit worker and completion worker.
fn workers() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        // The pool's size, for the log (`RAYON_NUM_THREADS` from outside shows here).
        tracing::info!(threads = rayon::current_num_threads(), "metal: rayon's global pool");
        if priority_level() >= 2 {
            // The global pool detiles viewed textures (`texture::refresh_viewed`) while the title's submission waits.
            rayon::broadcast(|_| raise_priority());
        }
        let _ = std::thread::Builder::new().name("victory metal submit".into()).spawn(|| {
            raise_priority();
            let Some(m) = super::metal() else { return };
            loop {
                let job = {
                    let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
                    while q.is_empty() {
                        q = SUBMIT_CV.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                    let first = q.pop_front().unwrap();
                    // Coalesce an Uploads job with an immediately-following non-empty Batch,
                    // and coalesce back-to-back queued non-empty Batches up to 56k words so
                    // steady-state CB count stays low while an idle queue still commits immediately.
                    let mut job = match first {
                        SubmitJob::Uploads { seq: up_seq, mut stream, staging }
                            if matches!(q.front(), Some(SubmitJob::Batch { words, .. }) if !words.is_empty()) =>
                        {
                            let Some(SubmitJob::Batch { seq: b_seq, words, keep_bytes, mut owed }) = q.pop_front() else {
                                unreachable!()
                            };
                            let up = stream.sealed();
                            let mut combined = Vec::with_capacity(up.len() + words.len());
                            combined.extend_from_slice(up);
                            combined.extend_from_slice(&words);
                            owed.staging.extend(staging);
                            SubmitJob::Batch { seq: up_seq.max(b_seq), words: combined, keep_bytes, owed }
                        }
                        other => other,
                    };
                    if let SubmitJob::Batch { ref mut seq, ref mut words, ref mut keep_bytes, ref mut owed } = job
                        && !words.is_empty()
                    {
                        const MAX_MERGED_WORDS: usize = 56_000;
                        while matches!(
                            q.front(),
                            Some(SubmitJob::Batch { words: next, .. })
                                if !next.is_empty() && words.len() + next.len() <= MAX_MERGED_WORDS
                        ) {
                            let Some(SubmitJob::Batch { seq: next_seq, words: next_words, keep_bytes: next_keep, owed: next_owed }) =
                                q.pop_front()
                            else {
                                unreachable!()
                            };
                            *seq = (*seq).max(next_seq);
                            words.push(super::Stream::BARRIER_WORD);
                            words.extend_from_slice(&next_words);
                            keep_bytes.extend(next_keep);
                            owed.writes.extend(next_owed.writes);
                            owed.signals.extend(next_owed.signals);
                            owed.pending_ids.extend(next_owed.pending_ids);
                            owed.segments.extend(next_owed.segments);
                            owed.pins.extend_from(next_owed.pins);
                            owed.staging.extend(next_owed.staging);
                        }
                    }
                    job
                };
                match job {
                    SubmitJob::Batch { seq, words, keep_bytes, owed } => {
                        if words.is_empty() {
                            let (pay_now, last) = {
                                let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                                let last = c.last;
                                let p = if can_pay_immediately(&c, m.completed()) {
                                    Some(owed)
                                } else {
                                    owe(&mut c.owed, last, owed);
                                    OWING.notify_one();
                                    None
                                };
                                (p, last)
                            };
                            record_committed_token(seq, last);
                            if let Some(mut owed) = pay_now {
                                pay(&mut owed);
                                drop(owed);
                                let mut s = state();
                                pump(&mut s);
                            }
                            continue;
                        }
                        let res = m.submit_words(&words);
                        drop(keep_bytes);
                        let serial = match res {
                            Ok(serial) => {
                                if sync() {
                                    m.wait(serial, Duration::from_secs(2));
                                }
                                Some(serial)
                            }
                            Err(bad) => {
                                for upload in &owed.staging {
                                    upload.submission_failed();
                                }
                                if STREAM_ERRORS.fetch_add(1, Ordering::Relaxed) == 0 {
                                    tracing::error!(word = bad, "metal: a recorded stream did not decode");
                                }
                                None
                            }
                        };
                        let mut owed = owed;
                        let s = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            let s = match serial {
                                Some(s) => {
                                    c.last = c.last.max(s);
                                    s
                                }
                                None => c.last,
                            };
                            owed.serial = s;
                            owe(&mut c.owed, s, owed);
                            OWING.notify_one();
                            s
                        };
                        record_committed_token(seq, s);
                    }
                    SubmitJob::Uploads { seq, mut stream, staging } => {
                        let res = m.submit(&mut stream);
                        if res.is_err() {
                            for upload in &staging {
                                upload.submission_failed();
                            }
                        }
                        let s = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            match res {
                                Ok(serial) => {
                                    c.last = c.last.max(serial);
                                    owe(&mut c.owed, serial, Owed { staging, ..Default::default() });
                                    OWING.notify_one();
                                    serial
                                }
                                Err(_) => c.last,
                            }
                        };
                        record_committed_token(seq, s);
                    }
                    SubmitJob::Signal { fence, value, pending_id } => {
                        let immediate = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            if can_pay_immediately(&c, m.completed()) {
                                true
                            } else {
                                let last = c.last;
                                owe(
                                    &mut c.owed,
                                    last,
                                    Owed {
                                        signals: vec![(fence, value)],
                                        pending_ids: vec![pending_id],
                                        ..Default::default()
                                    },
                                );
                                OWING.notify_one();
                                false
                            }
                        };
                        if immediate {
                            crate::fence::set(fence as This, value);
                            finish_pending(&[pending_id]);
                        }
                    }
                    SubmitJob::Present { frame, size, texture, overlay } => {
                        note_present_on_submit(frame);
                        let tex_h = texture.as_ref().map_or(0, |t| t.handle);
                        let ov_h = overlay.as_ref().map_or(0, |t| t.handle);
                        m.present(frame, size, tex_h, ov_h);
                        drop(texture);
                        drop(overlay);
                        let mut pending = PENDING_PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
                        *pending = pending.saturating_sub(1);
                        PRESENT_CV.notify_all();
                    }
                    SubmitJob::Sync(pair) => {
                        let (lock, cv) = &*pair;
                        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *done = true;
                        cv.notify_all();
                    }
                }
            }
        });
        let _ = std::thread::Builder::new().name("victory metal completion".into()).spawn(|| {
            raise_priority();
            let Some(m) = super::metal() else { return };
            loop {
                let next = {
                    let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                    while c.owed.is_empty() {
                        c = OWING.wait_timeout(c, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                        if c.owed.is_empty() {
                            drop(c);
                            let mut s = state();
                            if !s.held.is_empty() {
                                // Held work whose waits a title store may meet.
                                pump(&mut s);
                            }
                            c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    c.owed.front().map_or(0, |(serial, _)| *serial)
                };
                m.wait(next, Duration::from_millis(100));
                if complete() {
                    let mut s = state();
                    pump(&mut s);
                }
            }
        });
    });
}

/// Carries a segment boundary's `need_barrier` across empty segments so a
/// barrier requested on an empty segment still fires before the next non-empty
/// segment in the same batch.
fn step_barrier(any_commands: bool, pending_barrier: &mut bool, need_barrier: bool, has_commands: bool) -> bool {
    if need_barrier {
        *pending_barrier = true;
    }
    if !has_commands {
        return false;
    }
    let emit = any_commands && *pending_barrier;
    *pending_barrier = false;
    emit
}

/// Empty batches and fence signals may pay immediately only once both the GPU
/// has reached `last` and no earlier serial's writes/signals are still queued
/// in `owed` waiting for the completion thread to pay them, or taken from it
/// and being paid by another thread ([`settle`]). The submit worker pays so
/// without [`PAYING`], which is right only while it alone adds to `owed`: what
/// another thread added meanwhile could be paid before it.
fn can_pay_immediately(c: &CompletionState, completed: u64) -> bool {
    c.owed.is_empty() && c.paying == 0 && completed >= c.last
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_segment_carries_barrier_to_next_non_empty_segment() {
        let mut any_commands = false;
        let mut pending = false;

        // First non-empty segment: no prior commands -> no barrier emitted.
        assert!(!step_barrier(any_commands, &mut pending, true, true));
        any_commands = true;
        assert!(!pending);

        // Empty segment requests a barrier: nothing emitted yet, carried forward.
        assert!(!step_barrier(any_commands, &mut pending, true, false));
        assert!(pending);

        // Second empty segment without its own barrier keeps pending set.
        assert!(!step_barrier(any_commands, &mut pending, false, false));
        assert!(pending);

        // Next non-empty segment (even with need_barrier=false) emits the carried barrier.
        assert!(step_barrier(any_commands, &mut pending, false, true));
        assert!(!pending);

        // Following non-empty segment without a barrier emits none.
        assert!(!step_barrier(any_commands, &mut pending, false, true));
    }

    #[test]
    fn fifo_completion_waits_while_earlier_owed_entries_remain_unpaid() {
        let mut c = CompletionState { owed: VecDeque::new(), last: 5, paying: 0 };
        assert!(can_pay_immediately(&c, 5));
        assert!(!can_pay_immediately(&c, 4));

        // Even once GPU completed >= last, queued unpaid writes/signals must go first.
        owe(&mut c.owed, 5, Owed { signals: vec![(1, 10)], ..Default::default() });
        assert!(!can_pay_immediately(&c, 5));
        assert!(!can_pay_immediately(&c, 99));

        // And those another thread took and is still paying.
        c.owed.pop_front();
        c.paying = 1;
        assert!(!can_pay_immediately(&c, 99));
        c.paying = 0;
        assert!(can_pay_immediately(&c, 5));
    }

    /// Several threads looking for what is finished at once, with the submit
    /// worker paying by itself what it finds nothing before: everything is
    /// paid once, in the order of the serials, and a thread that looked while
    /// nothing was due goes on.
    #[test]
    fn what_finished_serials_owe_is_paid_in_order_by_many_threads() {
        const SERIALS: u64 = 3000;
        let paying = Mutex::new(());
        let completion = Mutex::new(CompletionState { owed: VecDeque::new(), last: 0, paying: 0 });
        let (done, paid) = (AtomicU64::new(0), Mutex::new(Vec::new()));
        // A payment: long at times (a copy into title memory), then told of.
        let pay = |o: &mut Owed| {
            if o.serial % 7 == 0 {
                std::thread::sleep(Duration::from_micros(50));
            } else if o.serial % 3 == 0 {
                std::thread::yield_now();
            }
            paid.lock().unwrap().push(o.serial);
        };
        let mut alone = 0;
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while paid.lock().unwrap().len() < SERIALS as usize {
                        settle(&paying, &completion, || done.load(Ordering::Acquire), pay);
                    }
                });
            }
            for serial in 1..=SERIALS {
                let mut owed = Owed { serial, ..Default::default() };
                let mut c = completion.lock().unwrap();
                // (Every tenth comes when all before it is paid.)
                while serial % 10 == 0 && !can_pay_immediately(&c, done.load(Ordering::Acquire)) {
                    drop(c);
                    std::thread::yield_now();
                    c = completion.lock().unwrap();
                }
                if serial % 2 == 0 && can_pay_immediately(&c, done.load(Ordering::Acquire)) {
                    // (An empty batch behind the last serial, as the worker's.)
                    drop(c);
                    alone += 1;
                    pay(&mut owed);
                    continue;
                }
                c.last = serial;
                owe(&mut c.owed, serial, owed);
                drop(c);
                done.store(serial, Ordering::Release);
                if serial % 5 == 0 {
                    std::thread::sleep(Duration::from_micros(60));
                }
            }
        });
        let paid = paid.into_inner().unwrap();
        let first = paid.windows(2).find(|w| w[0] > w[1]);
        assert_eq!((paid.len() as u64, first), (SERIALS, None), "told of a later one first");
        assert!(alone >= SERIALS / 10, "{alone} paid by the worker at once");
        assert_eq!(completion.lock().unwrap().paying, 0);
    }
}
