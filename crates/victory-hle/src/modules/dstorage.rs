//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination (an address, or physical pages). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use victory_formats::bcpack::{self, Tables};
use victory_formats::zlib;
use victory_gpu::crash_trail::{self as trail, Kind as Trail};

use super::xasync::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put, text};
use crate::{HleModule, hle_export};

// mac: `VICTORY_DSTORAGE_INFLATE_CACHE=<MiB>`, inflated zlib requests kept.
mod inflate_cache;
mod query;
mod reread;
mod stats;

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    tracing::info!(path = name, iid = iid_text(iid), "dstorage: file opened");
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let generation = FILE_GENERATIONS.fetch_add(1, Ordering::Relaxed) + 1;
    let file =
        Instance::create(Object::new("dstorage file", &FILE_VTABLE), File { file, path: name, generation });
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name).unwrap_or_default(),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| StatusEntry(AtomicU64::new(S_OK as u32 as u64))).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus the queue's options, which the title sets to 1.
/// The console SDK's header: bit 0 is "auto-submit disabled", so the queue
/// waits for the title's Submit instead of submitting itself half full
/// (honoured with [`options_on`]).
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    options: u64,
}

/// [`QueueDesc::options`]: the queue submits only at the title's Submit.
const AUTO_SUBMIT_DISABLED: u64 = 1;

/// mac: `VICTORY_DSTORAGE_OPTIONS=1` (off by default): a queue created
/// with auto-submit disabled is not submitted half full, only at the
/// title's Submit (and when it is full while the title waits to enqueue,
/// which it could not get out of otherwise). Without it every queue
/// submits itself half full, holding back its reads into physical pages,
/// whose page lists the title may not have written yet.
fn options_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DSTORAGE_OPTIONS").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "VICTORY_DSTORAGE_OPTIONS=1: DirectStorage queues created with auto-submit disabled wait for the title's Submit"
            );
        }
        on
    })
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name).unwrap_or_default();
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        options = desc.options,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let mut lane = Lane::new(desc.priority, desc.capacity);
    lane.auto_submit = auto_submits(options_on(), desc.options);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    tracing::info!(size, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = u64::from(size);
    }
    S_OK
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// As the title named it (diagnostics).
    path: String,
    /// mac: this open's number, never given twice in a run: what the
    /// inflate cache keys a file by (`VICTORY_DSTORAGE_INFLATE_CACHE`), since
    /// an object's address may be a later open's.
    generation: u64,
}

/// The last [`File::generation`] given.
static FILE_GENERATIONS: AtomicU64 = AtomicU64::new(0);

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[StatusEntry]>,
}

// Keep the poll hint and HRESULT in one word. Every enqueue and completion
// replaces the whole word, so a poll cannot overwrite a completed result.
struct StatusEntry(AtomicU64);

impl StatusEntry {
    const AWAITED: u64 = 1 << 32;

    fn store(&self, result: HRESULT, order: Ordering) {
        self.0.store(result as u32 as u64, order);
    }

    fn poll(&self, awaited: bool) -> HRESULT {
        if !awaited {
            return self.0.load(Ordering::Acquire) as HRESULT;
        }
        // Observe pending and mark it in one operation, even across slot reuse.
        let pending = E_PENDING as u32 as u64;
        match self.0.compare_exchange(pending, pending | Self::AWAITED, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => E_PENDING,
            Err(value) => value as HRESULT,
        }
    }

    fn awaited(&self) -> bool {
        self.0.load(Ordering::Relaxed) & Self::AWAITED != 0
    }
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    poll_status(this, index, false)
}

fn poll_status(this: Array, index: u32, awaited: bool) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.poll(awaited))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    let done = poll_status(this, index, awaited_on()) != E_PENDING;
    if !done {
        stats::pending_poll();
    }
    done
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// How many batches of a class may start their last read before a waiting
/// queue without a status entry is given priority. Also bounds shortest-first.
const MAX_BATCH_BYPASS: u64 = 8;
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    /// Since the last debug summary: requests, bytes written, time spent
    /// running them.
    done: (u64, u64, std::time::Duration),
    refused: u64,
    /// BCPack bytes written and time spent on them.
    bcpack: (u64, std::time::Duration),
    /// Requests into physical pages.
    pages: u64,
    since: Option<std::time::Instant>,
    /// mac: commands keep the sequence numbers of their enqueue order while
    /// held ([`order_on`], `VICTORY_DSTORAGE_ORDER=1`; Native-Victory-macOS
    /// f28024f6).
    ordered: bool,
    /// mac: Submits that released held commands after reads queued behind
    /// them were numbered, and the reads and status entries they released
    /// (with [`Lanes::ordered`] these keep their place, else they go
    /// behind the later reads).
    overtaken: [u64; 3],
    /// mac: `VICTORY_DSTORAGE_STATS=1`, the lag line ([`stats`]).
    stats: Option<Box<stats::Stats>>,
    /// mac: how to choose a queue within a class ([`batch_order`]), and the batches
    /// whose last read has started, by class: the age of one that waits.
    batch_order: BatchOrder,
    awaited: bool,
    /// Starts that chose a different lane than shortest batch alone.
    awaited_redirects: u64,
    batch_completions: [u64; 3],
}

/// Only bias shortest-first. Polling does not change an explicit oldest-first order.
fn awaited_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| batch_order() == BatchOrder::Shortest && std::env::var_os("VICTORY_DSTORAGE_AWAITED").is_some_and(|v| v == "1"))
}

/// The bytes a request counts for among the queues.
fn request_size(request: &Request) -> u64 {
    u64::from(request.destination_size.max(request.source_size)).max(1)
}

/// Within a priority class a batch consists of the reads before one status
/// entry. Shortest-first comes from WinMac (525a124, GPL-3.0). Oldest-first
/// adapts ZverDVD 0.4.0 (5d67cb06702ee94fc83286b6480bd3ffa9822cc1) for
/// callers that wait on the earliest status even when newer batches finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchOrder {
    RoundRobin,
    Shortest,
    Oldest,
}

fn parse_batch_order(value: Option<&str>) -> BatchOrder {
    match value.map(str::trim) {
        Some("1") => BatchOrder::Shortest,
        Some("oldest") => BatchOrder::Oldest,
        _ => BatchOrder::RoundRobin,
    }
}

fn batch_order() -> BatchOrder {
    static ORDER: OnceLock<BatchOrder> = OnceLock::new();
    *ORDER.get_or_init(|| {
        let order = parse_batch_order(std::env::var("VICTORY_DSTORAGE_BATCH").ok().as_deref());
        match order {
            BatchOrder::RoundRobin => {}
            BatchOrder::Shortest => tracing::info!(
                "VICTORY_DSTORAGE_BATCH=1: DirectStorage reads the batch with the fewest bytes left first (at most {MAX_BATCH_BYPASS} ahead of one that waits)"
            ),
            BatchOrder::Oldest => tracing::info!(
                "VICTORY_DSTORAGE_BATCH=oldest: DirectStorage reads the earliest status batch first within each priority class"
            ),
        }
        order
    })
}

/// mac: whether DirectStorage commands keep the sequence numbers of their
/// enqueue order while a queue that submitted itself holds them (from
/// Native-Victory-macOS f28024f6, their issue #550): only with
/// `VICTORY_DSTORAGE_ORDER=1`. Without it a held read into physical pages,
/// and a status entry behind it, are numbered only at the title's Submit:
/// after plain reads queued later, so held reads start after those, and a
/// status entry waits for later reads and can report their failure.
fn order_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DSTORAGE_ORDER").is_some_and(|v| v != "0");
        if on {
            tracing::info!(
                "VICTORY_DSTORAGE_ORDER=1: held DirectStorage reads and status entries keep their enqueue order"
            );
        }
        on
    })
}

/// Whether a queue created with `options` submits itself half full;
/// `honoured`: [`options_on`].
fn auto_submits(honoured: bool, options: u64) -> bool {
    !(honoured && options & AUTO_SUBMIT_DISABLED != 0)
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Left out when the queue submitted itself, until the title's Submit:
    /// reads into physical pages and the status entries behind them, with
    /// the sequence numbers of their enqueue order when
    /// [`Lanes::ordered`] (else `None`: numbered at the Submit).
    held: Vec<(Option<u64>, Command)>,
    /// mac: a read was numbered while this lane held a read (queued later
    /// than it), since the last Submit that released the held ones.
    overtaken: bool,
    /// Submitted, by sequence number: reads not started, status entries
    /// not written, reads running, and failures not yet reported.
    reads: BTreeMap<u64, Request>,
    statuses: BTreeMap<u64, Status>,
    running: BTreeSet<u64>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
    /// Whether the queue submits itself half full (unless the title
    /// disabled that, [`options_on`]).
    auto_submit: bool,
    /// mac ([`Lanes::batch_order`]): the first status entry with reads ahead of it
    /// not started (`None`: the title has queued none behind them yet), their
    /// bytes (shortest-first only), and the class's finished batches when
    /// they became the first (`None`: no read waits).
    head_batch_status: Option<u64>,
    head_batch_remaining: u64,
    head_batch_epoch: Option<u64>,
    /// mac (`VICTORY_DSTORAGE_STATS=1`): the bytes read since the last status
    /// entry, and the entries written since the scheduler last took them:
    /// microseconds from queued to written, and their batch's bytes.
    batch_bytes: u64,
    written: Vec<(u32, u64)>,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    staging: u64,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: STAGING,
                    starved: false,
                    clock: [0; 3],
                    now: 0,
                    lane_now: [0; 3],
                    done: Default::default(),
                    refused: 0,
                    bcpack: Default::default(),
                    pages: 0,
                    since: None,
                    ordered: order_on(),
                    overtaken: [0; 3],
                    stats: stats::on().then(Box::default),
                    batch_order: batch_order(),
                    awaited: awaited_on(),
                    awaited_redirects: 0,
                    batch_completions: [0; 3],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        // One worker per core.
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| {
                        super::priority::dstorage_worker();
                        work(scheduler)
                    })
                    .is_ok()
            })
            .count();
        tracing::info!(workers = started, "dstorage: workers");
        super::startup_report::start();
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Requests finished since the start, failed ones too.
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// mac (`VICTORY_STARTUP_REPORT`): requests finished since the start.
pub(super) fn finished() -> u64 {
    FINISHED.load(Ordering::Relaxed)
}

/// mac (`VICTORY_STARTUP_REPORT`): what the queues hold, a line each for
/// those that hold anything. Never waits for the scheduler: whoever keeps it
/// locked may be what a start waits for.
pub(super) fn state() -> Vec<String> {
    if finished() == 0 {
        return vec!["no request was finished".into()];
    }
    let Some(scheduler) = scheduler() else {
        return vec!["no worker runs".into()];
    };
    match scheduler.lanes.try_lock() {
        Ok(lanes) => lanes.state(),
        Err(std::sync::TryLockError::Poisoned(lanes)) => lanes.into_inner().state(),
        Err(std::sync::TryLockError::WouldBlock) => vec!["the scheduler is locked".into()],
    }
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler) {
    let mut input = Vec::new();
    let mut lanes = scheduler.lock();
    loop {
        let Some(job) = lanes.start() else {
            lanes = scheduler
                .work
                .wait(lanes)
                .unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        // `VICTORY_MIPS_ON_CARD`: a mip handle is no memory to write; a request
        // that names one fails.
        let result = if names_handle(&job.request) { Err(E_INVALIDARG) } else { execute(&job.request, &mut input) };
        // A read into a mip handle's transient buffer: its bytes are in (or
        // failed), and the buffer it completes is detiled and its upload
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose upload is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = take_hold(&job.request) {
            victory_gpu::mips::landed(into, result.is_ok());
        }
        // mac (`VICTORY_THREAD_PRIORITY=record_feed`, one load without it): its priority as macOS has it, for the line.
        super::priority::feed_tick();
        lanes = scheduler.lock();
        lanes.finish(&job, result);
        lanes.count(&job, started);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    /// See [`state`].
    fn state(&self) -> Vec<String> {
        let holds = |l: &Lane| l.unsubmitted.len() + l.held.len() + l.reads.len() + l.running.len() + l.statuses.len() + l.failures.len();
        let mut rows: Vec<_> = self.lanes.iter().filter(|(_, l)| holds(l) > 0).collect();
        rows.sort_by_key(|(id, _)| **id);
        let mut lines = vec![format!(
            "{} queues, {} with something in them; staging {} of {} KiB{}",
            self.lanes.len(),
            rows.len(),
            self.staged >> 10,
            self.staging >> 10,
            if self.starved { ", a read waits for room" } else { "" },
        )];
        lines.extend(rows.iter().map(|(id, l)| {
            format!(
                "queue {id} class {}: {} not submitted, {} held back, {} reads not started, {} running, {} status entries not written, {} failures not reported{}",
                l.class,
                l.unsubmitted.len(),
                l.held.len(),
                l.reads.len(),
                l.running.len(),
                l.statuses.len(),
                l.failures.len(),
                if l.closed { ", closed" } else { "" },
            )
        }));
        lines
    }

    /// Counts a finished request; every 5 s a debug line sums them up.
    fn count(&mut self, job: &Job, started: std::time::Instant) {
        if super::read_stats::on() {
            super::read_stats::add(source_name(&job.request), u64::from(job.request.source_size));
        }
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        if job.request.options & PAGE_DESTINATION != 0 {
            self.pages += 1;
        }
        if let Some(stats) = self.stats.as_deref_mut() {
            let (source, written) = (job.request.source_size, job.request.destination_size);
            stats.finished(job.seq, started.elapsed(), source, written);
        }
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() >= 5 {
            // Roll over the counters even when the debug event is filtered out.
            // The info-level lag line must report this interval only.
            let staging_waits = std::mem::take(&mut self.refused);
            let page_destinations = std::mem::take(&mut self.pages);
            let waiting: usize = self.lanes.values().map(|l| l.reads.len()).sum();
            if let Some(stats) = self.stats.as_deref_mut() {
                let now = stats::Now {
                    waiting,
                    running: self.lanes.values().map(|l| l.running.len()).sum(),
                    held: self.lanes.values().map(|l| l.held.len()).sum(),
                    staged: self.staged,
                    staging: self.staging,
                    staging_waits,
                };
                let line = stats.line(elapsed, &now);
                if self.awaited {
                    let redirects = std::mem::take(&mut self.awaited_redirects);
                    tracing::info!("{line}; awaited redirects {redirects}");
                } else {
                    tracing::info!("{line}");
                }
            }
            let reading = READING.swap(0, Ordering::Relaxed) as f64 / 1e9;
            tracing::debug!(
                requests = *requests,
                mb_per_s = format_args!("{:.1}", *bytes as f64 / elapsed.as_secs_f64() / 1e6),
                busy_workers = format_args!("{:.2}", busy.as_secs_f64() / elapsed.as_secs_f64()),
                reading_workers = format_args!("{:.2}", reading / elapsed.as_secs_f64()),
                staging_waits,
                bcpack_mb = self.bcpack.0 / 1_000_000,
                bcpack_workers = format_args!("{:.2}", self.bcpack.1.as_secs_f64() / elapsed.as_secs_f64()),
                page_destinations,
                waiting,
                "dstorage: last {:.1} s",
                elapsed.as_secs_f64()
            );
            self.done = Default::default();
            self.bcpack = Default::default();
            self.since = None;
        }
    }

    /// Starts the next read of the class with the least virtual time, choosing
    /// its lane by [`Lanes::batch_order`], if the staging buffer has room for it
    /// (or nothing else holds any).
    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        let of_class = busy().filter(|(_, l)| l.class == class);
        let mut redirected = false;
        let id = if self.batch_order != BatchOrder::RoundRobin {
            let completions = self.batch_completions[class];
            let mut awaited = None;
            let best = of_class
                .filter_map(|(&id, l)| {
                    let first = *l.reads.keys().next()?;
                    let passed = l.head_batch_epoch.map_or(0, |since| completions.saturating_sub(since)) >= MAX_BATCH_BYPASS;
                    let key = match l.head_batch_status {
                        // Older status numbers already take priority. Keep the
                        // bypass limit for queues awaiting their first status.
                        Some(status) if self.batch_order == BatchOrder::Oldest => (1u8, status, 0, first, id),
                        // Passed by enough others: the oldest such first. (Reads
                        // with no entry behind them too: a batch of more than
                        // half a queue is submitted before its entry comes, and
                        // the title may stand at the full queue until they go.)
                        status if passed => (0u8, status.unwrap_or(first), l.head_batch_remaining, first, id),
                        Some(status) => (1, l.head_batch_remaining, status, first, id),
                        // Reads nothing waits for yet take turns by bytes.
                        None => (2, l.clock, first, first, id),
                    };
                    // A later polled entry also depends on this head batch.
                    // Ignore entries waiting only for already running reads.
                    if self.awaited && key.0 == 1 && awaited.is_none_or(|a| key < a)
                        && let Some(status) = l.head_batch_status
                        && l.statuses.range(status..).any(|(_, s)| s.entry().awaited())
                    {
                        awaited = Some(key);
                    }
                    Some(key)
                })
                .min()?;
            // Aged lanes always win, even against a continuous stream of polls.
            let chosen = if best.0 == 0 { best } else { awaited.unwrap_or(best) };
            redirected = chosen != best;
            chosen.4
        } else {
            of_class.filter_map(|(&id, l)| Some((l.clock, *l.reads.keys().next()?, id))).min()?.2
        };
        let lane = self.lanes.get_mut(&id)?;
        let (&seq, &request) = lane.reads.first_key_value()?;
        let staging = staging_bytes(&request);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            self.refused += 1;
            return None;
        }
        if redirected {
            self.awaited_redirects += 1;
        }
        lane.reads.pop_first();
        lane.running.insert(seq);
        self.staged += staging;
        let size = request_size(&request);
        if self.batch_order != BatchOrder::RoundRobin {
            if self.batch_order == BatchOrder::Shortest {
                lane.head_batch_remaining = lane.head_batch_remaining.saturating_sub(size);
            }
            let next = lane.reads.keys().next().copied();
            let done = lane.head_batch_status.is_some_and(|status| next.is_none_or(|next| next > status));
            self.batch_completions[class] += u64::from(done);
            if done {
                // (What follows is another batch, whether its entry is there or not.)
                lane.head_batch_epoch = None;
            }
            if done || next.is_none() {
                lane.recompute_head_batch(self.batch_completions[class], self.batch_order);
            }
        }
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            staging,
        })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        FINISHED.fetch_add(1, Ordering::Relaxed);
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            lane.running.remove(&job.seq);
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
                if let Some(stats) = self.stats.as_deref_mut() {
                    stats.failed();
                }
            }
            lane.flush();
            if let Some(stats) = self.stats.as_deref_mut() {
                stats.written(lane.written.drain(..));
            }
        }
    }

    /// Moves a queue's enqueued commands to the workers (the title's
    /// Submit).
    fn submit(&mut self, id: u64) {
        self.submit_as(id, true);
    }

    /// As [`Lanes::submit`]; `explicit` false when a half-full queue submits
    /// itself, which leaves reads into physical pages for the title's
    /// Submit: their page lists point into the title's page table, which
    /// the title fills for the batch in its own submit path, right
    /// before Submit (`sub_1400e88f0`), so until then they name no page or a
    /// page that now holds something else. A status entry behind a held
    /// read waits with it.
    fn submit_as(&mut self, id: u64, explicit: bool) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        // mac: with `ordered` (Native-Victory-macOS f28024f6), commands are
        // numbered in enqueue order as they leave `unsubmitted`, held ones
        // too; without it, held ones get theirs at the Submit, after reads
        // queued later.
        let ordered = self.ordered;
        let mut held = Vec::new();
        if explicit {
            if std::mem::take(&mut lane.overtaken) && !lane.held.is_empty() {
                let reads = lane.held.iter().filter(|(_, c)| matches!(c, Command::Read(_))).count();
                let [submits, overtaken, statuses] = &mut self.overtaken;
                *submits += 1;
                *overtaken += reads as u64;
                *statuses += (lane.held.len() - reads) as u64;
            }
            held = std::mem::take(&mut lane.held);
        }
        // WinMac v0.1.14 (77ead6e), 2026 WinMac contributors, GPL-3.0-or-later.
        // Keep the allocation so the next batch can reuse it under the scheduler lock.
        // Assign the same contiguous sequence range before processing held
        // commands. Drain in place so no second command buffer is needed.
        let queued = lane.unsubmitted.drain(..);
        let first = self.next_seq;
        if ordered {
            self.next_seq += queued.len() as u64;
        }
        let numbered = queued
            .enumerate()
            .map(|(i, command)| (ordered.then(|| first + i as u64), command));
        for (seq, command) in held.into_iter().chain(numbered) {
            let hold = !explicit
                && match &command {
                    Command::Read(r) => r.options & PAGE_DESTINATION != 0,
                    Command::Status(_) if ordered => lane
                        .held
                        .iter()
                        .any(|(s, c)| *s < seq && matches!(c, Command::Read(_))),
                    Command::Status(_) => !lane.held.is_empty(),
                };
            if hold {
                lane.held.push((seq, command));
                continue;
            }
            let seq = seq.unwrap_or_else(|| {
                self.next_seq += 1;
                self.next_seq - 1
            });
            match command {
                Command::Read(request) => {
                    if lane.held.iter().any(|(_, c)| matches!(c, Command::Read(_))) {
                        lane.overtaken = true;
                    }
                    lane.reads.insert(seq, request);
                    lane.batch_bytes += request_size(&request);
                    if let Some(stats) = self.stats.as_deref_mut() {
                        stats.submitted(seq, class, lane.reads.len());
                    }
                }
                Command::Status(mut status) => {
                    status.batch = std::mem::take(&mut lane.batch_bytes);
                    lane.statuses.insert(seq, status);
                }
            }
        }
        lane.flush();
        if let Some(stats) = self.stats.as_deref_mut() {
            stats.written(lane.written.drain(..));
        }
        if self.batch_order != BatchOrder::RoundRobin {
            lane.recompute_head_batch(self.batch_completions[class], self.batch_order);
        }
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            held: Vec::new(),
            overtaken: false,
            reads: BTreeMap::new(),
            statuses: BTreeMap::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            closed: false,
            auto_submit: true,
            head_batch_status: None,
            head_batch_remaining: 0,
            head_batch_epoch: None,
            batch_bytes: 0,
            written: Vec::new(),
        }
    }

    /// Looks again which status entry the first waiting read is for, and the
    /// bytes before it for shortest-first. The batch's age starts at `epoch`
    /// when its reads come first in the queue, the entry queued behind them
    /// or not yet, and goes on when it comes.
    fn recompute_head_batch(&mut self, epoch: u64, order: BatchOrder) {
        let status = self.reads.keys().next().and_then(|&first| Some(*self.statuses.range(first + 1..).next()?.0));
        let same = self.head_batch_status.is_none() || self.head_batch_status == status;
        self.head_batch_epoch = match self.head_batch_epoch {
            _ if self.reads.is_empty() => None,
            Some(since) if same => Some(since),
            _ => Some(epoch),
        };
        self.head_batch_status = status;
        // Oldest compares globally unique status numbers (or the first
        // read's sequence on aged lanes without a status). Counting the
        // bytes again on every submit cannot change that order.
        self.head_batch_remaining = if order == BatchOrder::Shortest {
            status.map_or(0, |status| {
                self.reads.range(..status).map(|(_, r)| request_size(r)).sum()
            })
        } else {
            0
        };
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len()
            + self.held.len()
            + self.reads.len()
            + self.statuses.len()
            + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some((&seq, _)) = self.statuses.first_key_value() {
            // mac: held reads numbered before the entry (only with
            // `Lanes::ordered`; else held reads have no number yet, and the
            // entries behind them are held too).
            let held_read = self
                .held
                .iter()
                .find_map(|(s, c)| s.filter(|_| matches!(c, Command::Read(_))));
            let waiting = self.reads.keys().next().copied();
            if held_read
                .into_iter()
                .chain(waiting)
                .chain(self.running.first().copied())
                .any(|s| s < seq)
            {
                return;
            }
            let Some((_, status)) = self.statuses.pop_first() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            if let Some(queued) = status.queued {
                self.written.push((stats::micros(queued.elapsed()), status.batch));
            }
        }
    }
}

/// Bytes reserved for a file input and for the intermediate decoded by
/// zlib before BCPack. Both buffers coexist during the inflation step.
fn staging_bytes(request: &Request) -> u64 {
    let options = request.options;
    let buffered = options & (ZLIB | BCPACK | PAGE_DESTINATION) != 0;
    let input = if buffered && options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    };
    let intermediate = if options & ZLIB != 0 && options & BCPACK != 0 {
        u64::from(request.intermediate_size)
    } else {
        0
    };
    input + intermediate
}

/// Tells `victory_gpu::mips` that a read into a mip handle's transient buffer
/// was dropped unrun, as failed: its change does not wait for it any more
/// ([`take_hold`]). Not under the scheduler's lock: it may complete a buffer.
fn drop_unrun(command: &Command) {
    if let Command::Read(request) = command
        && let Some(into) = take_hold(request)
    {
        victory_gpu::mips::landed(into, false);
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Lanes {
        lanes: map, stats, ..
    } = &mut *lanes;
    let Some(lane) = map.get_mut(&id) else {
        return;
    };
    if let Some(stats) = stats.as_deref_mut() {
        stats.dropped(lane.reads.keys().copied());
    }
    lane.closed = true;
    let mut dropped = std::mem::take(&mut lane.unsubmitted);
    dropped.extend(lane.held.drain(..).map(|(_, command)| command));
    dropped.extend(std::mem::take(&mut lane.reads).into_values().map(Command::Read));
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    drop(lanes);
    scheduler.finished.notify_all();
    dropped.iter().for_each(drop_unrun);
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// the title's packages need neither, so requests with them fail.

const PAGE: usize = 64 * 1024;

enum Command {
    Read(Request),
    Status(Status),
}

/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// mac (`VICTORY_DSTORAGE_STATS=1`): when the title queued it, and the
    /// bytes of the reads queued since the status entry before.
    queued: Option<std::time::Instant>,
    batch: u64,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn new(array: Array, index: u32) -> Status {
        Status { array, index, queued: stats::on().then(std::time::Instant::now), batch: 0 }
    }

    fn entry(&self) -> &StatusEntry {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    super::priority::ordered(false);
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    hold(&request);
    queue(this, Command::Read(request));
}

/// `VICTORY_MIPS_ON_CARD` (a table beside the queue, so that a request stays
/// the title's plain 0x48 bytes): the holds of the requests whose address
/// destination lies in a mip handle's transient buffer
/// (`victory_gpu::mips::destination`), from their enqueue to their end, by
/// destination and size. Two requests of one destination and size hold the
/// same bytes, so either's hold serves either. From the WinMac port
/// (GPL-3.0), as what uses it is.
type Holds = HashMap<(usize, u32), Vec<victory_gpu::mips::Destination>>;
static HOLDS: Mutex<Option<Holds>> = Mutex::new(None);
/// Holds in [`HOLDS`]: with none a request's end takes no lock.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Whether `request` has an address destination the mip handles may know.
fn address_destination(request: &Request) -> bool {
    // In tests the mip handles are asked without the switch (it is read once
    // per process): a destination none of them knows is title memory.
    (cfg!(test) || victory_gpu::mips::on()) && request.options & PAGE_DESTINATION == 0 && !request.destination.is_null()
}

/// Asks where `request`'s destination lies, at its enqueue: one in a mip
/// handle's transient buffer holds the buffer's memory from here until the
/// request has run ([`take_hold`]) or is dropped unrun ([`drop_unrun`]).
fn hold(request: &Request) {
    if !address_destination(request) {
        return;
    }
    let at = request.destination as usize;
    let into = victory_gpu::mips::destination(at, request.destination_size as usize);
    if matches!(into, victory_gpu::mips::Destination::Buffer(_)) {
        let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        holds.get_or_insert_with(HashMap::new).entry((at, request.destination_size)).or_default().push(into);
        HELD.fetch_add(1, Ordering::Release);
    }
}

/// The hold `request` took at its enqueue, if any.
fn take_hold(request: &Request) -> Option<victory_gpu::mips::Destination> {
    if HELD.load(Ordering::Acquire) == 0 || !address_destination(request) {
        return None;
    }
    let key = (request.destination as usize, request.destination_size);
    let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let map = holds.as_mut()?;
    let list = map.get_mut(&key)?;
    let into = list.pop();
    if list.is_empty() {
        map.remove(&key);
    }
    if into.is_some() {
        HELD.fetch_sub(1, Ordering::Release);
    }
    into
}

/// Whether `request`'s address destination is a mip handle itself.
fn names_handle(request: &Request) -> bool {
    address_destination(request) && victory_gpu::mips::is_handle(request.destination as u64)
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(this, Command::Status(Status::new(array, index)));
}

/// Adds a command to the queue; blocks while the queue is full, and
/// submits on its own once half of it is enqueued, as the console does.
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return drop_unrun(&command);
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            drop(lanes);
            return drop_unrun(&command); // closed: dropped (a status releases its array)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with reads held for a Submit the title cannot make while it
        // waits here: they go now, page lists as they are.
        if !lane.held.is_empty() {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!("dstorage: a full queue's reads into physical pages start before the title's Submit");
            }
            lanes.submit(id);
            scheduler.work.notify_all();
            continue; // Recheck capacity: submission can finish statuses inline.
        } else if !lane.auto_submit && !lane.unsubmitted.is_empty() {
            // mac: full of requests that wait for a Submit the title cannot
            // make while it waits here (`VICTORY_DSTORAGE_OPTIONS`).
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!("dstorage: a full queue with auto-submit disabled submitted before the title's Submit");
            }
            lanes.submit(id);
            scheduler.work.notify_all();
            continue; // Recheck capacity: submission can finish statuses inline.
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        drop(lanes);
        return drop_unrun(&command);
    };
    lane.unsubmitted.push(command);
    if lane.auto_submit && lane.unsubmitted.len() >= (lane.capacity / 2).max(1) {
        let capacity = lane.capacity;
        lanes.submit_as(id, false);
        scheduler.work.notify_all();
        let held = lanes.lanes.get(&id).map_or(0, |l| l.held.len());
        let n = AUTO_SUBMITS.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                capacity,
                held,
                "dstorage: a queue half full submitted itself; reads into physical pages wait for the title's Submit"
            );
        }
    }
}

extern "system" fn submit(this: QueueRef) {
    super::priority::ordered(true);
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len() + l.held.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    let before = lanes.overtaken[0];
    lanes.submit(id);
    scheduler.work.notify_all();
    let [submits, reads, statuses] = lanes.overtaken;
    if submits != before && submits.is_power_of_two() {
        let order = if lanes.ordered { "1" } else { "off" };
        let place = if lanes.ordered { "they keep their enqueue order" } else { "they go behind the later reads" };
        tracing::info!(
            "dstorage: {submits} Submits released held commands after later reads: reads reordered {reads}, \
             statuses matched {statuses} (VICTORY_DSTORAGE_ORDER={order}: {place})"
        );
    }
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Reads, inflates and/or unpacks, and writes one request.
fn execute(request: &Request, input: &mut Vec<u8>) -> Result<(), HRESULT> {
    execute_as(request, input, bcpack_direct())
}

/// mac: `VICTORY_DSTORAGE_BCPACK_DIRECT=1` (off by default), from vodka-macos
/// e64c6ae's BCPack path (`dstorage/store.rs`), without its disk store: a
/// BCPack request's buffers are the worker's own, kept between requests
/// ([`Scratch`]), where each request allocated and zeroed new ones: the
/// inflated source of a zlib-then-BCPack request (its intermediate size, up
/// to 24 MiB) and, for a destination of scattered physical pages, the
/// unpacked bytes before they are written to the pages. BCPack is still
/// unpacked straight into the destination otherwise, as before. The bytes
/// written are the same; what it saves (allocation, zeroing, the first
/// touch of fresh pages under Rosetta) is not measured yet.
fn bcpack_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DSTORAGE_BCPACK_DIRECT").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                keep_mib = Scratch::KEEP >> 20,
                "VICTORY_DSTORAGE_BCPACK_DIRECT=1: BCPack requests reuse each worker's buffers"
            );
        }
        on
    })
}

/// A worker's reusable buffer for `VICTORY_DSTORAGE_BCPACK_DIRECT`.
/// The limit applies to retained capacity, including spare space for growth.
struct Scratch(std::cell::RefCell<Vec<u8>>);

impl Scratch {
    /// The most kept per buffer and worker: two buffers a worker, so with
    /// the pool's workers a bound of its own beside the staging budget,
    /// which counts a request's intermediate only while it runs.
    const KEEP: usize = 4 << 20;

    const fn new() -> Self {
        Self(std::cell::RefCell::new(Vec::new()))
    }

    /// Runs `f` on the buffer's first `len` bytes. Bytes there may be an
    /// earlier request's: `f` reads only what it wrote.
    fn with<R>(&self, len: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
        if len > Self::KEEP {
            // Avoid holding a second allocation during the largest requests.
            drop(self.0.take());
            return f(&mut vec![0; len]);
        }
        let mut buffer = self.0.borrow_mut();
        if buffer.len() < len {
            // An ordinary resize from 3 to 4 MiB can retain 6 MiB. Keep
            // geometric growth for smaller requests and cap its last step.
            if buffer.capacity() < len {
                let capacity = (buffer.capacity() * 2).clamp(len, Self::KEEP);
                let additional = capacity - buffer.len();
                buffer.reserve_exact(additional);
            }
            buffer.resize(len, 0);
        }
        f(&mut buffer[..len])
    }
}

thread_local! {
    /// The inflated source of a zlib-then-BCPack request.
    static INFLATED: Scratch = const { Scratch::new() };
    /// A BCPack request's unpacked bytes for scattered physical pages.
    static SCATTERED: Scratch = const { Scratch::new() };
}

/// The inflated bytes of a plain zlib request from a file
/// (`VICTORY_DSTORAGE_INFLATE_CACHE`): kept from before, or read and
/// inflated now and kept within `budget` (a shard's). `None` when the read
/// or the stream fails: the request then goes the usual way, which reads it
/// again and writes and reports as it always did.
fn cached_inflate(request: &Request, input: &mut Vec<u8>, budget: usize) -> Option<std::sync::Arc<Vec<u8>>> {
    // SAFETY: a file object we created (no memory source: the caller
    // checked the options); the title keeps it open.
    let generation = unsafe { &*request.source.cast::<Instance<File>>() }.state.generation;
    let key = inflate_cache::Key {
        generation,
        offset: request.offset,
        source: request.source_size,
        size: request.destination_size,
    };
    if let Some(bytes) = inflate_cache::get(&key) {
        return Some(bytes);
    }
    let source = read_source(request, input).ok()?;
    let mut data = vec![0; request.destination_size as usize];
    let n = inflate(&source, &mut data).ok()?;
    data.truncate(n);
    let data = std::sync::Arc::new(data);
    inflate_cache::keep(key, data.clone(), budget);
    Some(data)
}

/// [`execute`], with `direct`: `VICTORY_DSTORAGE_BCPACK_DIRECT`.
fn execute_as(request: &Request, input: &mut Vec<u8>, direct: bool) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name).unwrap_or_default(),
            hr = format_args!("{:#010x}", hr as u32),
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        return into_destination(request, size, |out| read_into(request, out).map(|()| size))
            .map_err(|hr| fail(hr, "copying"));
    }
    // mac (`VICTORY_DSTORAGE_INFLATE_CACHE`): a plain zlib request from a
    // file whose stream inflated before is written from what it gave.
    let mut cache_tried = false;
    if options == ZLIB && inflate_cache::Key::fits(size) {
        let budget = inflate_cache::shard_budget();
        cache_tried = budget > 0;
        if cache_tried && let Some(bytes) = cached_inflate(request, input, budget) {
            into_destination(request, size, |out| {
                out[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            })?;
            tracing::trace!(offset = request.offset, size, "dstorage: request done (inflate cache)");
            return Ok(());
        }
    }
    // A failed cache fill has already spent the first read. The ordinary
    // path below is its second and last attempt.
    let inflate_source = |source: &[u8], out: &mut [u8]| {
        reread::inflate(request, source, out, cache_tried, reread::when_enabled)
    };
    let tables = if bc != 0 {
        Some(bcpack_tables()?)
    } else {
        None
    };
    if cache_tried {
        // A hit or a successful first fill already returned above.
        stats::file_retry();
    }
    let source = read_source(request, input).map_err(|hr| fail(hr, "reading the source"))?;
    let done = || {
        tracing::trace!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            size,
            "dstorage: request done"
        );
    };
    // mac (`VICTORY_DSTORAGE_BCPACK_DIRECT`): BCPack through the worker's
    // own buffers.
    if let (true, Some(tables)) = (direct, tables) {
        let unpack = |packed: &[u8]| {
            into_destination_with(request, size, Some(&SCATTERED), |out| {
                unpack_bc(bc, packed, out, tables)
                    .map(|()| out.len())
                    .map_err(|e| fail(INVALID_DATA, &e.to_string()))
            })
        };
        if options & ZLIB != 0 {
            INFLATED.with(|scratch| {
                scratch.with(request.intermediate_size as usize, |packed| {
                    let n = inflate_source(&source, packed).map_err(|hr| fail(hr, "zlib"))?;
                    unpack(&packed[..n])
                })
            })?;
        } else {
            unpack(&source)?;
        }
        done();
        return Ok(());
    }
    // The console's order: zlib first, then BCPack.
    let source = if bc != 0 && options & ZLIB != 0 {
        let mut packed = vec![0; request.intermediate_size as usize];
        let n = inflate_source(&source, &mut packed).map_err(|hr| fail(hr, "zlib"))?;
        packed.truncate(n);
        Cow::Owned(packed)
    } else {
        source
    };
    into_destination(request, size, |out| match tables {
        Some(tables) => unpack_bc(bc, &source, out, tables)
            .map(|()| out.len())
            .map_err(|e| fail(INVALID_DATA, &e.to_string())),
        None => inflate_source(&source, out).map_err(|hr| fail(hr, "zlib")),
    })?;
    done();
    Ok(())
}

/// The wide lane decoder from HybridMac via ZverDVD v0.6.5, using the
/// tables already loaded and validated by this build. Both DirectStorage
/// paths come here after inflation and destination validation.
#[derive(Clone, Copy, PartialEq)]
enum BcMode {
    Scalar,
    Wide,
    Check,
}

fn unpack_bc(bc: u8, src: &[u8], out: &mut [u8], tables: &Tables) -> Result<(), bcpack::Error> {
    static MODE: OnceLock<BcMode> = OnceLock::new();
    static FAILED: AtomicBool = AtomicBool::new(false);
    let mode = *MODE.get_or_init(|| match std::env::var("VICTORY_BCPACK_FAST").as_deref() {
        Ok("wide") => BcMode::Wide,
        Ok("check") => BcMode::Check,
        _ => BcMode::Scalar,
    });
    unpack_bc_as(bc, src, out, tables, mode, &FAILED)
}

fn unpack_bc_as(
    bc: u8,
    src: &[u8],
    out: &mut [u8],
    tables: &Tables,
    mode: BcMode,
    failed: &AtomicBool,
) -> Result<(), bcpack::Error> {
    unpack_bc_with(bc, src, out, tables, mode, failed, |dst| bcpack::decode_wide(bc, src, dst, tables))
}

/// ZverDVD 0.6.5 catches Rust panics in the optional wide decoder. Keep
/// an unwind from stranding the worker and its ordered request. The guard
/// uses the decoder's existing staging. Only comparison adds a trial image.
/// The original decoder owns all final error decisions.
fn unpack_bc_with(
    bc: u8,
    src: &[u8],
    out: &mut [u8],
    tables: &Tables,
    mode: BcMode,
    failed: &AtomicBool,
    wide: impl FnOnce(&mut [u8]) -> Result<(), bcpack::Error>,
) -> Result<(), bcpack::Error> {
    if mode == BcMode::Scalar || failed.load(Ordering::Relaxed) {
        return bcpack::decode(bc, src, out, tables);
    }
    let attempt = |dst: &mut [u8]| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wide(dst))) {
            Ok(result) => result.is_ok(),
            Err(_) => {
                if !failed.swap(true, Ordering::Relaxed) {
                    tracing::error!(bc, "BCPack wide decoder panicked, disabling it and using scalar decoding");
                }
                false
            }
        }
    };
    if mode == BcMode::Check {
        // Check mode always publishes the established decoder's bytes.
        bcpack::decode(bc, src, out, tables)?;
        let mut trial = vec![0; out.len()];
        if !attempt(&mut trial) || trial.as_slice() != out {
            if !failed.swap(true, Ordering::Relaxed) {
                tracing::error!(bc, "BCPack comparison failed, disabling wide decoder");
            }
        } else {
            static CHECKED: AtomicU64 = AtomicU64::new(0);
            let checked = CHECKED.fetch_add(1, Ordering::Relaxed) + 1;
            if checked.is_power_of_two() {
                tracing::info!(checked, "BCPack wide results matched the scalar decoder");
            }
        }
        return Ok(());
    }
    if attempt(out) {
        return Ok(());
    }
    // Preserve request error handling on malformed data. A valid stream
    // refused by the new path disables it for the rest of this process.
    bcpack::decode(bc, src, out, tables)?;
    if !failed.swap(true, Ordering::Relaxed) {
        tracing::warn!(bc, "BCPack wide decoder refused a valid stream, using scalar decoding");
    }
    Ok(())
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let options = inflate_options();
    let n = zlib::inflate(source, out, options).map_err(|error| {
        tracing::debug!(%error, "dstorage: zlib stream");
        INVALID_DATA
    })?;
    if n < out.len() {
        // libdeflate may have written past `n` (within `out`), where miniz
        // leaves the title's bytes: count such streams.
        let short = SHORT_STREAMS.fetch_add(1, Ordering::Relaxed) + 1;
        if short.is_power_of_two() {
            tracing::info!(
                short,
                inflated = n,
                buffer = out.len(),
                inflater = options.inflater.name(),
                "dstorage: a zlib stream ended short of its buffer"
            );
        }
    }
    Ok(n)
}

/// zlib streams that ended short of their buffer.
static SHORT_STREAMS: AtomicU32 = AtomicU32::new(0);

/// `VICTORY_DSTORAGE_INFLATE=miniz|libdeflate` (default `miniz`): the
/// inflater; `VICTORY_DSTORAGE_SKIP_ADLER=1` (off by default): no Adler-32
/// check of the inflated bytes, with either inflater. Read once.
///
/// What the check changes today: a request that fails it has its bytes
/// written in place anyway (only through a buffer, pages apart, are they
/// dropped), and the title never looks at a request's result
/// (`into_destination`). Skipped, a corrupt stream is written and goes
/// unreported.
fn inflate_options() -> zlib::Options {
    static OPTIONS: OnceLock<zlib::Options> = OnceLock::new();
    *OPTIONS.get_or_init(|| {
        let mut options = zlib::Options::default();
        if let Ok(name) = std::env::var("VICTORY_DSTORAGE_INFLATE") {
            match zlib::Inflater::parse(&name) {
                Some(inflater) => options.inflater = inflater,
                None => tracing::warn!("VICTORY_DSTORAGE_INFLATE={name}: unknown, miniz it is"),
            }
        }
        if options.inflater != zlib::Inflater::Miniz {
            tracing::info!(
                "VICTORY_DSTORAGE_INFLATE={}: zlib streams inflated with it",
                options.inflater.name()
            );
        }
        if std::env::var_os("VICTORY_DSTORAGE_SKIP_ADLER").is_some_and(|v| v == "1") {
            options.check_adler = false;
            tracing::info!(
                inflater = options.inflater.name(),
                "VICTORY_DSTORAGE_SKIP_ADLER=1: zlib streams' Adler-32 not checked"
            );
        }
        options
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why} (more at debug)");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// Local tables supplied by the player.
#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the local BCPack tables: {e}"))
}

/// Tests decode streams made against tables of their own, from this folder.
#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR
        .get()
        .ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source<'a>(request: &Request, input: &'a mut Vec<u8>) -> Result<Cow<'a, [u8]>, HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Cow::Borrowed(bytes));
    }
    // Bound retained scratch per worker. Larger requests keep their existing
    // temporary allocation and release it before the worker takes another job.
    const KEEP: usize = 512 * 1024;
    if size <= KEEP {
        if size > input.capacity() {
            input.reserve_exact(size - input.len());
        }
        // Keep the initialized prefix for the worker. Alternating small and
        // large reads need no repeated zero fill. read_into either fills this
        // entire slice or fails, and never exposes a previous request's tail.
        if input.len() < size {
            input.resize(size, 0);
        }
        let source = &mut input[..size];
        read_into(request, source)?;
        return Ok(Cow::Borrowed(source));
    }
    let mut bytes = vec![0; size];
    read_into(request, &mut bytes)?;
    Ok(Cow::Owned(bytes))
}

/// Nanoseconds workers spent reading files, for the debug summary.
static READING: AtomicU64 = AtomicU64::new(0);

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe {
            std::slice::from_raw_parts(request.source.cast(), out.len())
        });
        return Ok(());
    }
    request.offset.checked_add(out.len() as u64).ok_or(E_INVALIDARG)?;
    // SAFETY: a file object we created; the title keeps it open.
    let file = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .file;
    let started = std::time::Instant::now();
    let mut done = 0;
    let result = loop {
        if done == out.len() {
            break Ok(());
        }
        match file.seek_read(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) => break Err(from_win32(&error)),
        }
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    result
}

/// What a destination address range is, as the host's protection has it.
enum Destination {
    Writable,
    /// Some page is not committed (freed, or never given): writing would fault.
    Missing,
    /// Committed, but some region is not writable: the regions (base, size, protection) to open.
    ReadOnly(Vec<(usize, usize, u32)>),
}

static MISSING_WARNED: AtomicU32 = AtomicU32::new(0);
static READ_ONLY_WARNED: AtomicU32 = AtomicU32::new(0);
static PROTECTION_WARNED: AtomicU32 = AtomicU32::new(0);

/// The first few of a kind are logged, the rest counted (in the last line's `seen`).
fn warn_once(count: &AtomicU32, at: usize, len: usize, what: &'static str) {
    let seen = count.fetch_add(1, Ordering::Relaxed) + 1;
    if seen <= 8 || seen.is_power_of_two() {
        tracing::warn!(at = format_args!("{at:#x}"), len, seen, "{what}");
    }
}

fn writable_protection(protect: u32) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, PAGE_WRITECOPY};
    let base = protect & 0xff;
    protect & 0x100 == 0 // PAGE_GUARD
        && matches!(base, PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}

/// `VICTORY_DSTORAGE_CHECK`: whether each destination is looked at before it is written. Unset or `1` asks the kernel
/// (`victory_gpu::memory_writable`), and Wine only when the kernel says no or does not know: Wine answers under its
/// process-wide memory lock, where the workers would wait for each other and hold up the title's own memory calls.
/// `wine` asks Wine alone, `verify` asks both and counts where they differ, `0` looks at nothing, as before.
fn check_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_DSTORAGE_CHECK").unwrap_or_default().trim() {
        "0" => 3,
        "wine" => 0,
        "verify" => 2,
        _ => 1,
    })
}

fn destination_state(at: usize, len: usize) -> Destination {
    if at == 0 || at.checked_add(len.max(1)).is_none() {
        return Destination::Missing;
    }
    static FAST: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static DIFFER: AtomicU64 = AtomicU64::new(0);
    let mode = check_mode();
    if mode == 3 {
        return Destination::Writable;
    }
    if mode == 0 {
        return queried_state(at, len);
    }
    let known = victory_gpu::memory_writable(at, len) == Some(true);
    if known {
        FAST.fetch_add(1, Ordering::Relaxed);
    }
    let state = if known && mode == 1 { Destination::Writable } else { queried_state(at, len) };
    if known && !matches!(state, Destination::Writable) {
        DIFFER.fetch_add(1, Ordering::Relaxed);
    }
    let asked = ASKED.fetch_add(1, Ordering::Relaxed) + 1;
    if asked >= 1024 && asked.is_power_of_two() {
        tracing::info!(
            asked,
            without_wine = FAST.load(Ordering::Relaxed),
            differ = DIFFER.load(Ordering::Relaxed),
            "dstorage: destination checks (VICTORY_DSTORAGE_CHECK)"
        );
    }
    state
}

/// [`destination_state`] as Wine has it.
fn queried_state(at: usize, len: usize) -> Destination {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION};
    let end = at.saturating_add(len.max(1));
    let (mut cursor, mut closed) = (at, Vec::new());
    while cursor < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // Wine may return only a prefix of a large region. Keep checking
        // until all bytes are covered, including a partial last page.
        if !query::region(cursor, &mut info) {
            return Destination::Missing;
        }
        let (base, size) = (info.BaseAddress as usize, info.RegionSize);
        if info.State != MEM_COMMIT || size == 0 {
            return Destination::Missing;
        }
        let region_end = base.saturating_add(size).min(end);
        if base > cursor || region_end <= cursor {
            return Destination::Missing;
        }
        if !writable_protection(info.Protect) {
            closed.push((cursor, region_end - cursor, info.Protect));
        }
        cursor = region_end;
    }
    if closed.is_empty() { Destination::Writable } else { Destination::ReadOnly(closed) }
}

/// The destination was checked before decoding. A region may have gone away
/// in the meantime. If one cannot be opened, undo every successful change
/// and fail just this request, without attempting the copy.
fn open_for_write(regions: &[(usize, usize, u32)]) -> Result<Vec<(usize, usize, u32)>, HRESULT> {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut restore = Vec::with_capacity(regions.len());
    for &(at, len, protect) in regions {
        let mut old = 0;
        // SAFETY: VirtualProtect validates the address range. The old protection is a local word.
        if unsafe { VirtualProtect(at as *const c_void, len, PAGE_READWRITE, &mut old) } == 0 {
            warn_once(&PROTECTION_WARNED, at, len, "dstorage: cannot open a destination for writing");
            close_after_write(restore)?;
            return Err(INVALID_DATA);
        }
        restore.push((at, len, if old != 0 { old } else { protect }));
    }
    Ok(restore)
}

fn close_after_write(restore: Vec<(usize, usize, u32)>) -> Result<(), HRESULT> {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut result = Ok(());
    for (at, len, protect) in restore.into_iter().rev() {
        let mut old = 0;
        // SAFETY: these are the changes successfully made by open_for_write.
        if unsafe { VirtualProtect(at as *const c_void, len, protect, &mut old) } == 0 {
            warn_once(&PROTECTION_WARNED, at, len, "dstorage: cannot restore a destination's protection");
            result = Err(INVALID_DATA);
        }
    }
    result
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so an address is written in place;
/// physical pages are too when they are consecutive pages of one
/// allocation, and otherwise go through a buffer.
fn into_destination(
    request: &Request,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    into_destination_with(request, len, None, fill)
}

/// [`into_destination`], the buffer for scattered pages from `scratch`
/// (`VICTORY_DSTORAGE_BCPACK_DIRECT`) when given, else allocated.
fn into_destination_with(
    request: &Request,
    len: usize,
    scratch: Option<&'static std::thread::LocalKey<Scratch>>,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    // mac: what lands where, for the crash trail (one load without it). The
    // pages of a page destination are noted as they are looked up
    // (`xmem::runs`).
    let kept = trail::on();
    if kept {
        let at = match request.options & MEMORY_SOURCE {
            0 => request.offset,
            _ => request.source as u64,
        };
        super::xmem::READ_FROM.set(trail::source(source_name(request), at));
    }
    let note = |state: u32| {
        if kept {
            let from = super::xmem::READ_FROM.get();
            trail::note(Trail::ReadTo, request.destination as u64, len as u64, state, from);
        }
    };
    if request.options & PAGE_DESTINATION == 0 {
        note(0);
        // Raw reads land through the kernel, which does not fault into the
        // GPU side's guard on title buffers; open them first.
        let _writing = victory_gpu::kernel_will_write(request.destination as usize, len);
        // mac: what it goes to must take a write (`VICTORY_DSTORAGE_CHECK`,
        // from WinMac 038a342).
        let at = request.destination as usize;
        match destination_state(at, len) {
            Destination::Writable => {}
            Destination::Missing => {
                warn_once(&MISSING_WARNED, at, len, "dstorage: a destination is not committed memory; the request fails");
                note(2);
                return Err(INVALID_DATA);
            }
            Destination::ReadOnly(regions) => {
                // The console's DMA writes past CPU protection. A decoder that faults here takes its worker thread
                // down, and the world stops streaming. Decode aside, open the pages, copy, put them back.
                let copied = (|| {
                    let mut data = vec![0; len];
                    let n = fill(&mut data)?;
                    if n > data.len() {
                        return Err(INVALID_DATA);
                    }
                    let restore = open_for_write(&regions)?;
                    // SAFETY: all regions opened and the count fits the decoded buffer and destination.
                    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), at as *mut u8, n) };
                    close_after_write(restore)?;
                    warn_once(&READ_ONLY_WARNED, at, len, "dstorage: copied into a read-only destination and restored protection");
                    Ok(())
                })();
                note(if copied.is_ok() { 1 } else { 2 });
                return copied;
            }
        }
        // mac: the pages it goes to are summed when it has ended (lab runs).
        let targets = (super::page_check::every().is_some() || super::page_find::on())
            .then(|| super::xmem::read_targets(request.destination as usize, len));
        if let Some(targets) = targets.as_ref().filter(|_| super::page_check::every().is_some()) {
            super::page_check::begins(targets);
        }
        // SAFETY: the title's destination holds `destination_size` bytes, at
        // least `len`, and nothing else writes it until completion.
        let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
        let done = fill(out).map(drop);
        note(if done.is_ok() { 1 } else { 2 });
        if let Some(mut targets) = targets {
            if super::page_find::on() {
                super::page_find::read(&targets, super::xmem::READ_FROM.get());
            }
            if super::page_check::every().is_some() {
                super::xmem::mark_textures(&mut targets);
                super::page_check::ends(targets, super::xmem::READ_FROM.get());
            }
        }
        return done;
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let count = (offset + len).div_ceil(PAGE);
    // The title's page list, copied: the title may still be filling it
    // (below), so each attempt is judged by the list it wrote through, not
    // by a later read of it.
    let list = || {
        // SAFETY: the title passes a page number per 64 KiB of destination,
        // which holds at least `len` bytes from `offset`.
        unsafe { std::slice::from_raw_parts(request.destination.cast::<usize>(), count) }.to_vec()
    };
    // Consecutive pages of one allocation (the usual case): written in
    // place through one view.
    if let Some(mut window) = super::xmem::page_window(&list(), offset, len) {
        return fill(window.bytes()).map(drop);
    }
    match scratch {
        Some(scratch) => scratch.with(|scratch| {
            scratch.with(len, |data| {
                let n = fill(data)?;
                write_scattered(request, offset, len, &list, &data[..n])
            })
        }),
        None => {
            let mut data = vec![0; len];
            let n = fill(&mut data)?;
            write_scattered(request, offset, len, &list, &data[..n])
        }
    }
}

/// Writes `data` (the first bytes of the destination's `len`) to the
/// physical pages the request's list names (`list` reads it), from `offset`
/// in the first.
fn write_scattered(
    request: &Request,
    offset: usize,
    len: usize,
    list: &dyn Fn() -> Vec<usize>,
    data: &[u8],
) -> Result<(), HRESULT> {
    let mut pages = list();
    if super::xmem::write_physical(&pages, offset, data) {
        return Ok(());
    }
    // Page number 0 is no page (numbers start at 0x10_0000): a list naming
    // it is one the title has not filled yet. The title writes a request's
    // page list after enqueueing it, and a queue half full is submitted on
    // its own, so a read can start first. Read the list again for a few
    // milliseconds before failing: the title never looks at a request's
    // result, so a failed one is a model or texture left unwritten.
    let mut rereads = 0;
    while pages.contains(&0) && rereads < LATE_LIST_TRIES {
        rereads += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = list();
        if !pages.contains(&0) && super::xmem::write_physical(&pages, offset, data) {
            let late = LATE_LISTS.fetch_add(1, Ordering::Relaxed) + 1;
            if late.is_power_of_two() {
                tracing::info!(
                    late,
                    rereads,
                    "dstorage: a page list filled after its request started: written late"
                );
            }
            return Ok(());
        }
    }
    // `still_empty`: the list still named page 0 after the last read;
    // else the pages it names could not be written.
    tracing::warn!(
        offset,
        len,
        pages = pages.len(),
        still_empty = pages.contains(&0),
        rereads,
        unknown = super::xmem::unknown_pages(&pages),
        list = format_args!("{:x?}", &pages[..pages.len().min(8)]),
        options = format_args!("{:#x}", request.options),
        file = source_name(request),
        file_offset = request.offset,
        "dstorage: a destination's physical pages could not be written; its request fails"
    );
    Err(E_INVALIDARG)
}

/// The file a request reads, as the title named it, or "memory".
fn source_name(request: &Request) -> &str {
    if request.options & MEMORY_SOURCE != 0 {
        return "memory";
    }
    // SAFETY: a file object we created; the title keeps it open.
    &unsafe { &*request.source.cast::<Instance<File>>() }.state.path
}

/// Queues that submitted themselves, half full (diagnostics).
static AUTO_SUBMITS: AtomicU32 = AtomicU32::new(0);

/// Milliseconds a page list naming page 0 is read again for.
const LATE_LIST_TRIES: u32 = 8;
/// Page lists filled after their request started (written late).
static LATE_LISTS: AtomicU32 = AtomicU32::new(0);

/// Slots by the 2020 order, which the argument shapes at the title's
/// call sites match (0x18, 0x20, 0x30 and 0x40 are called).
static QUEUE_VTABLE: Methods<12> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    /// `len` bytes of fresh committed memory of Wine's.
    fn committed(len: usize) -> usize {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: a fresh allocation.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        at
    }

    /// The kernel's answer never says writable where Wine says otherwise. Needs the bridge (`VICTORY_METAL_DLL`).
    #[test]
    fn the_kernel_knows_a_writable_destination() {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, MEM_RELEASE, PAGE_READONLY, VirtualFree, VirtualProtect};
        let at = committed(16 * PAGE);
        let Some(fresh) = victory_gpu::memory_writable(at, 16 * PAGE) else {
            assert!(std::env::var_os("VICTORY_METAL_DLL").is_none(), "the bridge gave no answer for Wine's memory");
            println!("no bridge: skipped");
            return;
        };
        assert!(fresh);
        let known = |at, len| victory_gpu::memory_writable(at, len);
        let mut old = 0;
        // SAFETY: our own allocation, changed and freed here.
        unsafe {
            assert_ne!(VirtualProtect((at + 4 * PAGE) as *const c_void, PAGE, PAGE_READONLY, &mut old), 0);
            assert_eq!(known(at, 4 * PAGE), Some(true));
            assert_eq!(known(at, 4 * PAGE + 1), Some(false), "one byte into the read-only page");
            assert_eq!(known(at + 4 * PAGE, 8), Some(false));
            assert_eq!(known(at + 5 * PAGE, 11 * PAGE), Some(true));
            assert!(matches!(destination_state(at + 3 * PAGE, 3 * PAGE), Destination::ReadOnly(r) if r[0].0 == at + 4 * PAGE));
            assert_ne!(VirtualFree((at + 8 * PAGE) as *mut c_void, PAGE, MEM_DECOMMIT), 0);
            assert_ne!(known(at + 8 * PAGE, 8), Some(true), "decommitted");
            assert!(matches!(destination_state(at + 7 * PAGE, 2 * PAGE), Destination::Missing));
            assert_ne!(VirtualFree(at as *mut c_void, 0, MEM_RELEASE), 0);
            assert_ne!(known(at, 8), Some(true), "freed");
        }
    }

    #[test]
    fn a_failed_destination_open_rolls_back_and_the_next_copy_works() {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, MEM_RELEASE, PAGE_READONLY, VirtualFree, VirtualProtect};
        assert_ne!(check_mode(), 3, "this test needs destination checks enabled");
        let at = committed(3 * PAGE);
        let mut old = 0;
        let last = at + 2 * PAGE;
        // SAFETY: all three pages belong to this test. Decommit only the last one.
        unsafe {
            assert_ne!(VirtualProtect(at as *const c_void, PAGE, PAGE_READONLY, &mut old), 0);
            assert_ne!(VirtualProtect(last as *const c_void, PAGE, PAGE_READONLY, &mut old), 0);
        }
        let req = request(MEMORY_SOURCE, at as *mut c_void, 3 * PAGE, std::ptr::null(), 0, 0);
        assert!(matches!(queried_state(at, 3 * PAGE), Destination::ReadOnly(r) if r.len() == 2));
        let result = into_destination(&req, 3 * PAGE, |data| {
            data.fill(7);
            // SAFETY: simulate the last page going away while the read is in flight.
            assert_ne!(unsafe { VirtualFree(last as *mut c_void, PAGE, MEM_DECOMMIT) }, 0);
            Ok(data.len())
        });
        assert_eq!(result, Err(INVALID_DATA));
        assert!(matches!(queried_state(at, PAGE), Destination::ReadOnly(_)));
        // SAFETY: the first two pages are still committed and readable.
        assert_eq!(unsafe { *(at as *const u8) }, 0);
        let next = into_destination(&req, PAGE, |data| {
            data[0] = 42;
            Ok(1)
        });
        assert_eq!(next, Ok(()));
        assert!(matches!(queried_state(at, PAGE), Destination::ReadOnly(_)));
        // SAFETY: check the first byte before releasing our reservation.
        unsafe {
            assert_eq!(*(at as *const u8), 42);
            assert_ne!(VirtualFree(at as *mut c_void, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn a_destination_must_have_a_representable_range() {
        assert!(matches!(destination_state(0, 1), Destination::Missing));
        assert!(matches!(destination_state(usize::MAX - 1, 4), Destination::Missing));
    }

    /// The time of a check by ten threads at once, of small destinations at the start of a 4 GiB block, as Wine
    /// answers and as the kernel does. `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn checks_side_by_side() {
        const BLOCK: usize = 4 << 30;
        let at = committed(BLOCK);
        for (name, ask) in [
            (
                if query::enabled() { "limit" } else { "wine" },
                (|at, len| matches!(queried_state(at, len), Destination::Writable)) as fn(usize, usize) -> bool,
            ),
            ("kernel", |at, len| victory_gpu::memory_writable(at, len) == Some(true)),
        ] {
            for threads in [1usize, 10] {
                let (mut all, started) = (Vec::new(), Instant::now());
                std::thread::scope(|s| {
                    let hands: Vec<_> = (0..threads)
                        .map(|t| {
                            s.spawn(move || {
                                (0..400usize)
                                    .map(|i| {
                                        let begun = Instant::now();
                                        assert!(ask(at + (t * 400 + i) * PAGE, 48 << 10));
                                        begun.elapsed()
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    hands.into_iter().for_each(|h| all.extend(h.join().unwrap()));
                });
                let wall = started.elapsed();
                all.sort();
                println!("{name:6} {threads:2} threads: median {:?}, 99 % {:?}, longest {:?}, all {wall:?}", all[all.len() / 2], all[all.len() * 99 / 100], all[all.len() - 1]);
            }
        }
        // SAFETY: our own allocation.
        unsafe { windows_sys::Win32::System::Memory::VirtualFree(at as *mut c_void, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) };
    }

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        // SAFETY: every object here starts with the runtime header.
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let open: extern "system" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "system" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "system" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "system" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "system" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "system" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    /// Polls as the title does, then returns the entry's result.
    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "system" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, options), 0x18);
    }

    #[test]
    fn file_input_scratch_reuses_only_small_complete_reads() {
        let bytes = pattern(512 * 1024 + 1);
        let (_dir, file) = file_with(&bytes);
        let mut out = [0u8; 1];
        let mut scratch = Vec::new();
        for (offset, size) in [(32, 4096), (64, 512), (1, 512 * 1024), (13, 0), (3, 3), (17, 8192)] {
            let req = request(ZLIB, out.as_mut_ptr().cast(), 1, file, offset, size);
            let source = read_source(&req, &mut scratch).expect("file read");
            assert!(matches!(&source, Cow::Borrowed(_)));
            assert_eq!(source.as_ref(), &bytes[offset as usize..offset as usize + size]);
        }
        assert_eq!(scratch.len(), 512 * 1024);
        let reused = scratch.as_ptr();
        let oversized = request(ZLIB, out.as_mut_ptr().cast(), 1, file, 0, bytes.len());
        let source = read_source(&oversized, &mut scratch).expect("large file read");
        assert!(matches!(&source, Cow::Owned(_)));
        assert_eq!(source.as_ref(), bytes);
        drop(source);
        assert_eq!(scratch.as_ptr(), reused);

        let short = request(ZLIB, out.as_mut_ptr().cast(), 1, file, bytes.len() as u64 - 2, 8);
        assert!(read_source(&short, &mut scratch).is_err());
        let valid = request(ZLIB, out.as_mut_ptr().cast(), 1, file, 1, 8);
        assert_eq!(read_source(&valid, &mut scratch).unwrap().as_ref(), &bytes[1..9]);
        let full = request(ZLIB, out.as_mut_ptr().cast(), 1, file, 0, 512 * 1024);
        assert_eq!(read_source(&full, &mut scratch).unwrap().as_ref(), &bytes[..512 * 1024]);
        assert_eq!(scratch.as_ptr(), reused);
    }

    #[test]
    #[ignore = "measures warm file-backed DirectStorage reads"]
    fn benchmark_zlib_file_input() {
        const REQUESTS: usize = 96;
        let mut state = 0x88_2231u32;
        let plain: Vec<u8> = (0..256 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 1);
        let (_dir, file) = file_with(&compressed);
        let mut out = vec![0u8; plain.len()];
        let job = request(
            ZLIB, out.as_mut_ptr().cast(), out.len(), file, 0, compressed.len(),
        );
        let mut input = Vec::new();
        for sample in 0..=7 {
            for _ in 0..8 {
                assert_eq!(execute(&job, &mut input), Ok(()));
            }
            let start = std::time::Instant::now();
            for _ in 0..REQUESTS {
                assert_eq!(execute(&job, &mut input), Ok(()));
            }
            let duration = start.elapsed();
            assert_eq!(out, plain);
            if sample > 0 {
                eprintln!("dstorage-input sample={sample} requests={REQUESTS} wall_ns={}", duration.as_nanos());
            }
        }
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        // Requests in flight together run in any order, so none of them
        // shares a destination (failed ones leave theirs undefined).
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] =
            buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        // Segment 0: a read past the end, then a bad stream; the first wins.
        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        // Segment 1: two reads.
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        // Segment 2: a BCPack request (BC7) whose stream is empty fails.
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    #[test]
    fn only_an_honoured_option_stops_a_queue_submitting_itself() {
        assert!(auto_submits(false, AUTO_SUBMIT_DISABLED));
        assert!(auto_submits(true, 0));
        assert!(auto_submits(true, 2));
        assert!(!auto_submits(true, AUTO_SUBMIT_DISABLED));
    }

    #[test]
    fn half_a_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        enqueue_status(queue, array, 0); // the second of four: no submit needed
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, pattern(64)[8..24]);
    }

    /// Lanes without workers: what `start` picks, and when statuses land.
    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            pages: 0,
            since: None,
            ordered: false,
            overtaken: [0; 3],
            stats: None,
            batch_order: BatchOrder::RoundRobin,
            awaited: false,
            awaited_redirects: 0,
            batch_completions: [0; 3],
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let lane = lanes.lanes.get_mut(&id).unwrap();
        lane.unsubmitted.push(Command::Read(r));
    }

    #[test]
    fn the_state_names_each_queue_that_holds_something() {
        let mut l = lanes(STAGING);
        for id in 0..3 {
            l.lanes.insert(id, Lane::new(1, 8));
        }
        assert_eq!(l.state(), ["3 queues, 0 with something in them; staging 0 of 32768 KiB"]);
        read(&mut l, 1, 0, 2048);
        read(&mut l, 1, 0, 2048);
        l.submit(1);
        let job = l.start().unwrap();
        read(&mut l, 1, 0, 16);
        let queue = "queue 1 class 2: 1 not submitted, 0 held back, 1 reads not started, 1 running, 0 status entries not written, 0 failures not reported";
        assert_eq!(l.state(), [format!("3 queues, 1 with something in them; staging {} of 32768 KiB", l.staged >> 10), queue.into()]);
        let before = finished();
        l.finish(&job, Ok(()));
        assert!(finished() > before);
        assert!(l.state()[1].contains("1 reads not started, 0 running"));
    }

    #[test]
    fn a_forced_status_only_submit_frees_capacity_without_a_worker() {
        let mut l = lanes(STAGING);
        let mut lane = Lane::new(1, 2);
        lane.auto_submit = false;
        let array = status_array(1).cast::<Instance<StatusArray>>();
        add_ref_instance(array);
        let status = Status::new(array, 0);
        status.entry().store(E_PENDING, Ordering::Release);
        lane.unsubmitted.push(Command::Status(status));
        assert_eq!(lane.entries() + 1, lane.capacity);
        l.lanes.insert(0, lane);
        l.submit(0);
        assert_eq!(l.lanes[&0].entries(), 0);
        assert!(l.lanes[&0].reads.is_empty());
        assert_eq!(status_result(array, 0), S_OK);
        release(array);
    }

    // Adapted from WinMac 77ead6e to cover R7's held page reads.
    #[test]
    fn submit_keeps_command_capacity_across_batches() {
        let mut l = lanes(STAGING);
        l.ordered = true;
        l.batch_order = BatchOrder::Shortest;
        l.lanes.insert(0, Lane::new(1, 4));
        l.lanes.insert(1, Lane::new(1, 4));
        read(&mut l, 0, PAGE_DESTINATION, 16);
        read(&mut l, 0, 0, 32);
        let pending = &l.lanes[&0].unsubmitted;
        let allocation = (pending.as_ptr(), pending.capacity());
        let check_drained = |l: &Lanes| {
            let pending = &l.lanes[&0].unsubmitted;
            assert!(pending.is_empty());
            assert_eq!((pending.as_ptr(), pending.capacity()), allocation);
        };

        l.submit_as(0, false); // Half full. The page read waits for Submit.
        check_drained(&l);
        assert_eq!(l.lanes[&0].held.len(), 1);
        read(&mut l, 1, 0, 48);
        l.submit(1);
        read(&mut l, 0, 0, 64);
        l.submit(0);
        check_drained(&l);

        let lane = &l.lanes[&0];
        assert!(lane.held.is_empty());
        assert_eq!(l.next_seq, 4);
        let reads: Vec<_> = lane
            .reads
            .iter()
            .map(|(&seq, r)| (seq, r.source_size))
            .collect();
        assert_eq!(reads, [(0, 16), (1, 32), (3, 64)]);
        assert_eq!(l.lanes[&1].reads[&2].source_size, 48);
    }

    #[test]
    fn priorities_share_by_bytes_about_tenfold() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 4096));
        l.lanes.insert(1, Lane::new(1, 4096));
        l.lanes.insert(2, Lane::new(2, 4096)); // real-time: as high
        for _ in 0..400 {
            for id in 0..3 {
                read(&mut l, id, 0, 4096);
            }
        }
        (0..3).for_each(|id| l.submit(id));
        let mut started = [0u32; 3];
        for _ in 0..330 {
            let job = l.start().unwrap();
            started[job.lane as usize] += 1;
            l.finish(&job, Ok(()));
        }
        // Normal gets about a tenth of what high and real-time get together.
        assert_eq!(started[1] + started[2], 300, "{started:?}");
        assert_eq!(started[0], 30, "{started:?}");
        assert!(started[1].abs_diff(started[2]) <= 1, "{started:?}");
    }

    #[test]
    fn reporting_window_resets_even_without_a_debug_subscriber() {
        let mut l = lanes(STAGING);
        l.stats = Some(Box::default());
        l.lanes.insert(0, Lane::new(1, 4));
        for (waits, pages) in [(2, 3), (0, 0)] {
            read(&mut l, 0, 0, 4096);
            l.submit(0);
            let job = l.start().unwrap();
            l.finish(&job, Ok(()));
            l.refused += waits;
            l.pages += pages;
            let now = std::time::Instant::now();
            l.since = Some(now - std::time::Duration::from_secs(6));
            l.count(&job, now);
            assert_eq!((l.refused, l.pages, l.done.0), (0, 0, 0));
            assert!(l.since.is_none());
        }
    }

    /// `VICTORY_DSTORAGE_STATS`: a read is open from its Submit to its
    /// worker's end, and the line sums the window up.
    #[test]
    fn the_lag_line_counts_reads_from_submit_to_done() {
        let mut l = lanes(STAGING);
        l.stats = Some(Box::default());
        l.lanes.insert(0, Lane::new(1, 64)); // high
        read(&mut l, 0, 0, 4096);
        read(&mut l, 0, 0, 4096);
        l.submit(0);
        let job = l.start().unwrap();
        l.finish(&job, Err(INVALID_DATA));
        l.count(&job, std::time::Instant::now());
        let now = stats::Now {
            waiting: 1,
            running: 0,
            held: 0,
            staged: 0,
            staging: STAGING,
            staging_waits: 0,
        };
        let line = l
            .stats
            .as_deref_mut()
            .unwrap()
            .line(std::time::Duration::from_secs(5), &now);
        assert!(line.contains("reads 1 "), "{line}");
        assert!(line.contains("(most on one queue 2)"), "{line}");
        assert!(line.contains("failed 1"), "{line}");
        assert!(line.contains("| 1 "), "high class: {line}");
    }

    #[test]
    fn same_class_status_batches_drain_to_completion_without_interleaving() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Shortest;
        let mut arrays = Vec::new();
        for id in 0..8u64 {
            l.lanes.insert(id, Lane::new(2, 64));
            let array = status_array(1).cast::<Instance<StatusArray>>();
            add_ref_instance(array);
            // SAFETY: an array we created.
            unsafe { (*array).state.entries[0].store(E_PENDING, Ordering::Release) };
            for _ in 0..4 {
                read(&mut l, id, 0, 4096);
            }
            l.lanes
                .get_mut(&id)
                .unwrap()
                .unsubmitted
                .push(Command::Status(Status::new(array, 0)));
            l.submit(id);
            arrays.push(array);
        }
        // Draining one status batch at a time means lane 0 flips after 4 reads,
        // lane 1 after 8, etc., instead of all 8 stalling until reads 25..32.
        for step in 1..=32usize {
            let job = l.start().unwrap();
            l.finish(&job, Ok(()));
            let completed = arrays
                .iter()
                .filter(|&&a| result(a.cast(), 0) == S_OK)
                .count();
            assert_eq!(completed, step / 4, "step {step}");
        }
        for array in arrays {
            release(array);
        }
    }

    fn pending_batch(l: &mut Lanes, id: u64, size: u32) -> Array {
        let array = status_array(1).cast::<Instance<StatusArray>>();
        add_ref_instance(array);
        let status = Status::new(array, 0);
        status.entry().store(E_PENDING, Ordering::Release);
        l.lanes.insert(id, Lane::new(2, 64));
        read(l, id, 0, size);
        l.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Status(status));
        l.submit(id);
        array
    }

    #[test]
    fn oldest_batch_order_is_opt_in() {
        assert_eq!(parse_batch_order(Some("1")), BatchOrder::Shortest);
        assert_eq!(parse_batch_order(Some("oldest")), BatchOrder::Oldest);
        for value in [None, Some(""), Some("0"), Some("other")] {
            assert_eq!(parse_batch_order(value), BatchOrder::RoundRobin);
        }
    }

    #[test]
    fn mixed_batches_keep_submission_order_and_shortest_ties() {
        // A held page batch, two equal-sized batches (the larger lane id
        // submits first), second batches on busy lanes and a read with no
        // status. Check global sequence numbers as well as the lane chosen.
        for (order, ordered, expected) in [
            (
                BatchOrder::Oldest,
                true,
                [(7, 0), (5, 2), (5, 3), (3, 5), (7, 7), (5, 9), (9, 11)],
            ),
            (
                BatchOrder::Oldest,
                false,
                [(5, 0), (5, 1), (3, 3), (7, 5), (7, 7), (5, 9), (9, 11)],
            ),
            (
                BatchOrder::Shortest,
                true,
                [(5, 2), (5, 3), (5, 9), (3, 5), (7, 0), (7, 7), (9, 11)],
            ),
            (
                BatchOrder::Shortest,
                false,
                [(5, 0), (5, 1), (5, 9), (3, 3), (7, 5), (7, 7), (9, 11)],
            ),
        ] {
            let mut l = lanes(STAGING);
            l.batch_order = order;
            l.ordered = ordered;
            for id in [7, 5, 3, 9] {
                l.lanes.insert(id, Lane::new(2, 64));
            }
            let array = status_array(5).cast::<Instance<StatusArray>>();
            let mark = |l: &mut Lanes, id: u64, index: u32| {
                add_ref_instance(array);
                let status = Status::new(array, index);
                status.entry().store(E_PENDING, Ordering::Release);
                l.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Status(status));
            };
            read(&mut l, 7, PAGE_DESTINATION, 768);
            mark(&mut l, 7, 0);
            l.submit_as(7, false);
            assert_eq!(l.lanes[&7].held.len(), 2);
            read(&mut l, 5, 0, 128);
            read(&mut l, 5, 0, 128);
            mark(&mut l, 5, 1);
            l.submit(5);
            read(&mut l, 3, 0, 256);
            mark(&mut l, 3, 2);
            l.submit(3);
            read(&mut l, 7, 0, 128);
            mark(&mut l, 7, 3);
            l.submit(7);
            read(&mut l, 5, 0, 128);
            mark(&mut l, 5, 4);
            l.submit(5);
            read(&mut l, 9, 0, 16);
            l.submit(9);
            assert_eq!(l.next_seq, 12);
            assert!((0..5).all(|i| status_result(array, i) == E_PENDING));
            let bytes = if order == BatchOrder::Shortest { 256 } else { 0 };
            assert_eq!(l.lanes[&5].head_batch_remaining, bytes);
            for pair in expected {
                let job = l.start().unwrap();
                assert_eq!((job.lane, job.seq), pair, "{order:?} ordered={ordered}");
                l.finish(&job, Ok(()));
            }
            assert!(l.start().is_none());
            assert!((0..5).all(|i| status_result(array, i) == S_OK));
            release(array);
        }
    }

    #[test]
    fn oldest_compares_status_entries_instead_of_first_reads() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Oldest;
        l.lanes.insert(0, Lane::new(2, 64));
        read(&mut l, 0, 0, 32);
        l.submit(0);
        let earlier = pending_batch(&mut l, 1, 4096);
        let later = status_array(1).cast::<Instance<StatusArray>>();
        add_ref_instance(later);
        let status = Status::new(later, 0);
        status.entry().store(E_PENDING, Ordering::Release);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Status(status));
        l.submit(0);
        for id in [1, 0] {
            let job = l.start().unwrap();
            assert_eq!(job.lane, id);
            l.finish(&job, Ok(()));
        }
        release(earlier);
        release(later);
    }

    #[test]
    fn oldest_uses_the_status_sequence_even_when_a_page_read_was_held() {
        for (order, first_lane) in [(BatchOrder::Shortest, 0), (BatchOrder::Oldest, 7)] {
            let mut l = lanes(STAGING);
            l.batch_order = order;
            l.ordered = true;
            let older = status_array(1).cast::<Instance<StatusArray>>();
            add_ref_instance(older);
            let status = Status::new(older, 0);
            status.entry().store(E_PENDING, Ordering::Release);
            l.lanes.insert(7, Lane::new(2, 4));
            read(&mut l, 7, PAGE_DESTINATION, 4096);
            l.lanes.get_mut(&7).unwrap().unsubmitted.push(Command::Status(status));
            l.submit_as(7, false);
            assert!(l.start().is_none());

            let newer = pending_batch(&mut l, 0, 64);
            l.submit(7);
            let first = l.start().unwrap();
            let second = l.start().unwrap();
            assert_eq!((first.lane, second.lane), (first_lane, 7 - first_lane));
            assert_eq!(status_result(older, 0), E_PENDING);
            assert_eq!(status_result(newer, 0), E_PENDING);
            l.finish(&first, Ok(()));
            let (done, pending) = if first_lane == 7 { (older, newer) } else { (newer, older) };
            assert_eq!(status_result(done, 0), S_OK);
            assert_eq!(status_result(pending, 0), E_PENDING);
            l.finish(&second, Ok(()));
            assert_eq!(status_result(pending, 0), S_OK);
            release(older);
            release(newer);
        }
    }

    #[test]
    fn awaited_is_opt_in_and_clears_on_reuse() {
        for enabled in [false, true] {
            let mut l = lanes(STAGING);
            l.batch_order = BatchOrder::Shortest;
            l.awaited = enabled;
            let small = pending_batch(&mut l, 0, 64);
            let large = pending_batch(&mut l, 1, 4096);
            assert_eq!(poll_status(large, 0, enabled), E_PENDING);
            assert_eq!(status_result(large, 0), E_PENDING);
            let first = l.start().unwrap();
            assert_eq!(first.lane, u64::from(enabled));
            l.finish(&first, Ok(()));
            let second = l.start().unwrap();
            l.finish(&second, Ok(()));
            assert_eq!(l.awaited_redirects, u64::from(enabled));
            assert_eq!(poll_status(large, 0, true), S_OK);
            // SAFETY: the test holds the original reference.
            let entry = &unsafe { &*large }.state.entries[0];
            entry.store(E_PENDING, Ordering::Release);
            assert!(!entry.awaited());
            release(small);
            release(large);
        }
    }

    #[test]
    fn awaited_cannot_bypass_an_aged_batch() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Shortest;
        l.awaited = true;
        let old = pending_batch(&mut l, 0, 64);
        for id in 1..=MAX_BATCH_BYPASS + 1 {
            let polled = pending_batch(&mut l, id, 4096);
            assert_eq!(poll_status(polled, 0, true), E_PENDING);
            let job = l.start().unwrap();
            assert_eq!(job.lane, if id <= MAX_BATCH_BYPASS { id } else { 0 });
            l.finish(&job, Ok(()));
            release(polled);
        }
        assert_eq!(l.awaited_redirects, MAX_BATCH_BYPASS);
        assert_eq!(status_result(old, 0), S_OK);
        release(old);
    }

    #[test]
    fn smaller_status_batch_preempts_larger_without_starving_it() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Shortest;
        let add_batch = |l: &mut Lanes, id: u64, count: usize, size: u32| {
            l.lanes.insert(id, Lane::new(2, 64));
            let array = status_array(1).cast::<Instance<StatusArray>>();
            add_ref_instance(array);
            // SAFETY: an array we created.
            unsafe { (*array).state.entries[0].store(E_PENDING, Ordering::Release) };
            for _ in 0..count {
                read(l, id, 0, size);
            }
            l.lanes
                .get_mut(&id)
                .unwrap()
                .unsubmitted
                .push(Command::Status(Status::new(array, 0)));
            l.submit(id);
            array
        };
        let large = add_batch(&mut l, 0, 16, 4096);
        let mut smalls = Vec::new();
        for i in 1..=(MAX_BATCH_BYPASS + 2) {
            smalls.push(add_batch(&mut l, i, 2, 1024));
        }
        // The first MAX_BATCH_BYPASS urgent small batches finish before the
        // large preload, then the aging cap promotes the large preload so it
        // finishes ahead of the remaining small batches (no starvation).
        let mut completion_order = Vec::new();
        let mut seen_large = false;
        let mut seen_small = vec![false; smalls.len()];
        while let Some(job) = l.start() {
            l.finish(&job, Ok(()));
            if !seen_large && result(large.cast(), 0) == S_OK {
                seen_large = true;
                completion_order.push(0u64);
            }
            for (idx, &a) in smalls.iter().enumerate() {
                if !seen_small[idx] && result(a.cast(), 0) == S_OK {
                    seen_small[idx] = true;
                    completion_order.push((idx + 1) as u64);
                }
            }
        }
        assert_eq!(
            completion_order.iter().position(|&id| id == 0),
            Some(MAX_BATCH_BYPASS as usize),
            "completion order: {completion_order:?}"
        );
        release(large);
        for array in smalls {
            release(array);
        }
    }

    /// Without the switch the queues of a class take turns, as before it.
    #[test]
    fn without_the_switch_queues_take_turns_by_bytes() {
        let mut l = lanes(STAGING);
        for (id, count) in [(0u64, 8), (1, 2)] {
            l.lanes.insert(id, Lane::new(2, 64));
            (0..count).for_each(|_| read(&mut l, id, 0, 4096));
            l.submit(id);
        }
        let order: Vec<u64> = std::iter::from_fn(|| l.start().map(|j| j.lane)).collect();
        assert_eq!(order, [0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
    }

    /// Small batches without end, one more after every read started: reads no
    /// status entry follows yet (a batch larger than half a queue, submitted
    /// before its entry) are passed by [`MAX_BATCH_BYPASS`] of them at most,
    /// and an entry that comes meanwhile does not start their wait again.
    #[test]
    fn reads_without_a_status_entry_are_not_starved() {
        for (order, entry_after, expected) in [
            (BatchOrder::Shortest, None, MAX_BATCH_BYPASS),
            (BatchOrder::Shortest, Some(5), MAX_BATCH_BYPASS),
            (BatchOrder::Oldest, None, MAX_BATCH_BYPASS),
            // As soon as the entry appears, it precedes all later ones.
            (BatchOrder::Oldest, Some(5), 5),
        ] {
            let mut l = lanes(STAGING);
            l.batch_order = order;
            l.lanes.insert(0, Lane::new(2, 64));
            (0..20).for_each(|_| read(&mut l, 0, 0, 1 << 20));
            l.submit(0);
            let array = status_array(1).cast::<Instance<StatusArray>>();
            let status = || {
                add_ref_instance(array);
                Command::Status(Status::new(array, 0))
            };
            let (mut passed, mut started) = (0, 0);
            for id in 1..200 {
                if entry_after == Some(passed) && started == 0 {
                    l.lanes.get_mut(&0).unwrap().unsubmitted.push(status());
                    l.submit(0);
                }
                l.lanes.insert(id, Lane::new(2, 64));
                read(&mut l, id, 0, 16);
                l.lanes.get_mut(&id).unwrap().unsubmitted.push(status());
                l.submit(id);
                let job = l.start().unwrap();
                if job.lane == 0 {
                    started += 1;
                } else if started == 0 {
                    passed += 1;
                }
                l.finish(&job, Ok(()));
            }
            assert_eq!((passed, started), (expected, 20), "{order:?} with an entry after {entry_after:?}");
            l.lanes.clear();
            release(array);
        }
    }

    /// A batch whose entry is there waits from when it comes first in its
    /// queue, not from when the batch before it did.
    #[test]
    fn the_next_batch_of_a_queue_waits_anew() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Shortest;
        let array = status_array(1).cast::<Instance<StatusArray>>();
        l.lanes.insert(0, Lane::new(2, 64));
        for _ in 0..2 {
            read(&mut l, 0, 0, 4096);
            add_ref_instance(array);
            l.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Status(Status::new(array, 0)));
        }
        read(&mut l, 0, 0, 4096); // and one with no entry yet
        l.submit(0);
        for batch in 1..=2 {
            let job = l.start().unwrap();
            l.finish(&job, Ok(()));
            assert_eq!(l.lanes[&0].head_batch_epoch, Some(batch));
        }
        assert_eq!(l.lanes[&0].head_batch_status, None);
        let job = l.start().unwrap();
        l.finish(&job, Ok(()));
        assert_eq!((l.lanes[&0].head_batch_epoch, l.batch_completions[2]), (None, 2));
        l.lanes.clear();
        release(array);
    }

    /// With it, reads no status entry follows yet give way to those of a
    /// batch, and are started all the same.
    #[test]
    fn reads_nothing_waits_for_go_after_batches() {
        let mut l = lanes(STAGING);
        l.batch_order = BatchOrder::Shortest;
        l.lanes.insert(0, Lane::new(2, 64));
        (0..3).for_each(|_| read(&mut l, 0, 0, 16));
        l.submit(0);
        l.lanes.insert(1, Lane::new(2, 64));
        let array = status_array(1).cast::<Instance<StatusArray>>();
        add_ref_instance(array);
        (0..2).for_each(|_| read(&mut l, 1, 0, 1 << 20));
        l.lanes.get_mut(&1).unwrap().unsubmitted.push(Command::Status(Status::new(array, 0)));
        l.submit(1);
        let order: Vec<u64> = std::iter::from_fn(|| l.start().map(|j| j.lane)).collect();
        assert_eq!(order, [1, 1, 0, 0, 0]);
        l.lanes.clear();
        release(array);
    }

    #[test]
    fn staging_bounds_compressed_bytes_in_flight() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 64));
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, 0, 1000); // raw: straight to its destination
        l.submit(0);
        let first = l.start().unwrap();
        assert!(l.start().is_none(), "60 + 60 > 100");
        l.finish(&first, Ok(()));
        let second = l.start().unwrap();
        let raw = l.start().unwrap();
        assert_eq!((second.staging, raw.staging), (60, 0));
        // Alone, a request larger than the buffer still runs.
        read(&mut l, 0, ZLIB, 500);
        l.submit(0);
        assert!(l.start().is_none());
        l.finish(&second, Ok(()));
        assert!(l.start().is_some());
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status::new(array, index))
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        // SAFETY: an array we created.
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0);
        let jobs: Vec<Job> = (0..3).map(|_| l.start().unwrap()).collect();
        // The last read and the first finish; the second then fails.
        l.finish(&jobs[2], Ok(()));
        l.finish(&jobs[0], Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&BC4_STREAM, 6);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn staging_bounds_zlib_bcpack_intermediates_from_memory() {
        with_test_tables();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&BC4_STREAM, 6);
        let mut outputs = [[0u8; 16]; 2];
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let options = ZLIB | (4 << 1) | MEMORY_SOURCE;
        let intermediate = 24 << 20;
        for out in &mut outputs {
            let mut r = request(
                options, out.as_mut_ptr().cast(), 16, packed.as_ptr().cast(), 0, packed.len(),
            );
            r.intermediate_size = intermediate;
            l.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Read(r));
        }
        l.submit(0);
        let first = l.start().expect("first read has space");
        assert_eq!(execute(&first.request, &mut Vec::new()), Ok(()));
        assert_eq!(outputs[0], bc4_blocks());
        let second = l.start();
        assert_eq!(
            l.staged,
            u64::from(intermediate),
            "charge allocated scratch, even for memory input"
        );
        assert!(second.is_none(), "two 24 MiB intermediates exceed the 32 MiB budget");
        l.finish(&first, Ok(()));
        let second = l.start().expect("first completion frees space");
        assert_eq!(execute(&second.request, &mut Vec::new()), Ok(()));
        l.finish(&second, Ok(()));
        assert_eq!(l.staged, 0);
        assert_eq!(outputs[1], bc4_blocks());
    }

    /// `VICTORY_DSTORAGE_BCPACK_DIRECT`: zlib-then-BCPack and BCPack alone
    /// write the same bytes through the worker's buffers, request after
    /// request, with stale bytes left in them from a longer one.
    #[test]
    fn bcpack_through_the_workers_buffers_writes_the_same_bytes() {
        with_test_tables();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&BC4_STREAM, 6);
        // A longer intermediate first leaves stale bytes past the stream.
        INFLATED.with(|s| s.with(BC4_STREAM.len() + 64, |b| b.fill(0xEE)));
        for direct in [false, true, true] {
            let mut out = [0u8; 16];
            let mut r = request(
                ZLIB | (4 << 1) | MEMORY_SOURCE,
                out.as_mut_ptr().cast(),
                16,
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.intermediate_size = BC4_STREAM.len() as u32;
            assert_eq!(execute_as(&r, &mut Vec::new(), direct), Ok(()), "zlib then BCPack, direct {direct}");
            assert_eq!(out, bc4_blocks(), "zlib then BCPack, direct {direct}");
            let mut out = [0u8; 16];
            let stream = BC4_STREAM.to_vec();
            let r = request(
                (4 << 1) | MEMORY_SOURCE,
                out.as_mut_ptr().cast(),
                16,
                stream.as_ptr().cast(),
                0,
                stream.len(),
            );
            assert_eq!(execute_as(&r, &mut Vec::new(), direct), Ok(()), "BCPack, direct {direct}");
            assert_eq!(out, bc4_blocks(), "BCPack, direct {direct}");
        }
    }

    /// `VICTORY_DSTORAGE_INFLATE_CACHE`: a stream from a file is inflated
    /// once and then served from what it gave; another open of the same
    /// file is another key; a bad stream is not kept.
    #[test]
    fn the_inflate_cache_serves_a_file_streams_bytes_again_and_keeps_no_failure() {
        let plain: Vec<u8> = (0..8192u32).map(|i| (i * 7 % 251) as u8).collect();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let (_dir, file) = file_with(&packed);
        let mut out = vec![0u8; plain.len()];
        let r = request(ZLIB, out.as_mut_ptr().cast(), plain.len(), file, 0, packed.len());
        let budget = 1 << 20;
        let first = cached_inflate(&r, &mut Vec::new(), budget).expect("inflates");
        assert_eq!(first.as_slice(), plain.as_slice());
        let again = cached_inflate(&r, &mut Vec::new(), budget).expect("kept");
        assert!(std::sync::Arc::ptr_eq(&first, &again), "served from the cache");
        let (_dir2, reopened) = file_with(&packed);
        let other = request(ZLIB, out.as_mut_ptr().cast(), plain.len(), reopened, 0, packed.len());
        let fresh = cached_inflate(&other, &mut Vec::new(), budget).expect("inflates");
        assert!(!std::sync::Arc::ptr_eq(&first, &fresh), "another open, another key");
        let mut bad = packed.clone();
        *bad.last_mut().unwrap() ^= 1;
        let (_dir3, broken) = file_with(&bad);
        let r = request(ZLIB, out.as_mut_ptr().cast(), plain.len(), broken, 0, bad.len());
        assert!(cached_inflate(&r, &mut Vec::new(), budget).is_none());
        assert!(cached_inflate(&r, &mut Vec::new(), budget).is_none(), "a failure is not kept");
    }

    // Separate from the process pool so each retry has a deterministic budget.
    fn retry_scheduler(staged: u64, free: usize) -> Scheduler {
        let mut state = lanes(staged + free as u64);
        state.staged = staged;
        Scheduler { lanes: Mutex::new(state), work: Condvar::new(), finished: Condvar::new() }
    }

    #[test]
    fn reread_recovers_a_bad_first_file_stream_only_with_spare_staging() {
        let plain = pattern(8192);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut contents = vec![0xff; 73];
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let bad = vec![0xff; packed.len()];
        for options in [ZLIB, ZLIB | PAGE_DESTINATION, ZLIB | (4 << 1)] {
            let mut out = vec![0; plain.len()];
            let mut r = request(options, out.as_mut_ptr().cast(), out.len(), file, 73, bad.len());
            if options & BCPACK != 0 {
                r.intermediate_size = plain.len() as u32;
            }
            let staged = staging_bytes(&r);
            let pool = retry_scheduler(staged, bad.len() + out.len() - 1);
            assert_eq!(reread::inflate(&r, &bad, &mut out, false, || Some(&pool)), Err(INVALID_DATA));
            assert_eq!(pool.lock().staged, staged);
            pool.lock().staging += 1;
            assert_eq!(reread::inflate(&r, &bad, &mut out, false, || Some(&pool)), Ok(plain.len()));
            assert_eq!(pool.lock().staged, staged);
            assert_eq!(out, plain);
        }
        release(file.cast::<Instance<File>>());
    }

    #[test]
    fn reread_does_not_replace_the_first_failure_with_partial_or_unchecked_bytes() {
        let plain = pattern(4096);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut wrong = packed.clone();
        *wrong.last_mut().unwrap() ^= 1;
        let bad = vec![0xff; packed.len()];
        for (bytes, size, offset) in [
            (&wrong[..], plain.len(), 0),
            (&packed[..], plain.len() + 1, 0),
            (&packed[..packed.len() - 1], plain.len(), 0),
            (&packed[..], plain.len(), u64::MAX),
        ] {
            let (_dir, file) = file_with(bytes);
            let mut out = vec![0xa5; size];
            let mut before = out.clone();
            let first = inflate(&bad, &mut before).unwrap_err();
            let r = request(ZLIB, out.as_mut_ptr().cast(), size, file, offset, bad.len());
            let pool = retry_scheduler(123, bad.len() + size);
            assert_eq!(reread::inflate(&r, &bad, &mut out, false, || Some(&pool)), Err(first));
            assert_eq!(pool.lock().staged, 123);
            assert_eq!(out, before);
            release(file.cast::<Instance<File>>());
        }
    }

    #[test]
    fn reread_skips_memory_cache_fallback_success_and_disabled_runs() {
        fn unexpected() -> Option<&'static Scheduler> {
            panic!("this stream must not be read again")
        }
        let plain = pattern(4096);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let (_dir, file) = file_with(&packed);
        let bad = vec![0xff; packed.len()];
        let mut out = vec![0; plain.len() + 1];
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, 0, bad.len());
        let memory = Request { options: ZLIB | MEMORY_SOURCE, source: bad.as_ptr().cast(), ..r };
        assert_eq!(reread::inflate(&memory, &bad, &mut out, false, unexpected), Err(INVALID_DATA));
        assert_eq!(reread::inflate(&r, &bad, &mut out, true, unexpected), Err(INVALID_DATA));
        assert_eq!(reread::inflate(&r, &bad, &mut out, false, || None), Err(INVALID_DATA));
        assert_eq!(reread::inflate(&r, &packed, &mut out, false, unexpected), Ok(plain.len()));
        assert_eq!(&out[..plain.len()], plain.as_slice());
        release(file.cast::<Instance<File>>());
    }

    #[test]
    fn a_workers_buffer_is_kept_up_to_its_bound_and_given_back_past_it() {
        let scratch = Scratch::new();
        scratch.with(100, |b| {
            assert_eq!(b.len(), 100);
            b.fill(7);
        });
        // Kept: a shorter request sees the earlier bytes, and keeps them.
        scratch.with(10, |b| assert_eq!(b, [7; 10]));
        assert_eq!(scratch.0.borrow().len(), 100);
        scratch.with(Scratch::KEEP + 1, |b| assert_eq!(b.len(), Scratch::KEEP + 1));
        assert_eq!(scratch.0.borrow().capacity(), 0, "past the bound it is given back");
    }

    #[test]
    fn scratch_growth_caps_spare_capacity_and_reuses_the_last_step() {
        let scratch = Scratch::new();
        let near = Scratch::KEEP * 3 / 4;
        scratch.with(near, |b| b[0] = 7);
        scratch.with(near + 1, |b| assert_eq!(b.len(), near + 1));
        assert!(scratch.0.borrow().capacity() <= Scratch::KEEP);
        let base = scratch.with(Scratch::KEEP, |b| {
            assert_eq!(b[0], 7);
            b.as_ptr()
        });
        assert_eq!(scratch.0.borrow().capacity(), Scratch::KEEP);
        for n in [0, 17, near, Scratch::KEEP] {
            scratch.with(n, |b| {
                assert_eq!(b.len(), n);
                assert_eq!(b.as_ptr(), base);
            });
        }
    }

    #[test]
    fn oversized_scratch_releases_the_old_buffer_before_the_callback() {
        let scratch = Scratch::new();
        scratch.with(Scratch::KEEP, |b| b[0] = 9);
        let last = scratch.with(Scratch::KEEP + 1, |b| {
            assert_eq!(scratch.0.borrow().capacity(), 0);
            b[Scratch::KEEP] = 23;
            b[Scratch::KEEP]
        });
        assert_eq!(last, 23);
        assert_eq!(scratch.0.borrow().capacity(), 0);
        scratch.with(32, |b| b.fill(3));
        scratch.with(12, |b| assert_eq!(b, [3; 12]));
        assert!(scratch.0.borrow().capacity() < Scratch::KEEP);
    }

    /// BCPack tables we made (uniform models; BC4 index pairs: low 3 bits,
    /// next 3 bits), in a folder kept for the test process.
    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    /// Two BC4 blocks from the format's test encoder: endpoints 10, -3 with
    /// indices p -> p & 7, then the same block plus 1 everywhere.
    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    /// What `BC4_STREAM` unpacks to.
    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_wide_and_check_match_the_scalar_worker() {
        with_test_tables();
        let tables = bcpack_tables().unwrap();
        for mode in [BcMode::Scalar, BcMode::Check, BcMode::Wide] {
            let failed = AtomicBool::new(false);
            let mut out = [0xaa; 16];
            unpack_bc_as(4, &BC4_STREAM, &mut out, tables, mode, &failed).unwrap();
            assert_eq!(out, bc4_blocks());
            assert!(unpack_bc_as(4, &BC4_STREAM[..10], &mut out, tables, mode, &failed).is_err());
            assert_eq!(out, bc4_blocks());
            assert!(!failed.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn bcpack_decoder_unwind_latches_off_and_keeps_scalar_bytes() {
        with_test_tables();
        let tables = bcpack_tables().unwrap();
        for mode in [BcMode::Wide, BcMode::Check] {
            let failed = AtomicBool::new(false);
            let mut out = [0xaa; 16];
            unpack_bc_with(4, &BC4_STREAM, &mut out, tables, mode, &failed, |dst| {
                dst[..8].fill(0xff);
                panic!("synthetic wide decoder failure")
            }).unwrap();
            assert!(failed.load(Ordering::Relaxed));
            assert_eq!(out, bc4_blocks());
            let mut attempted = false;
            out.fill(0);
            unpack_bc_with(4, &BC4_STREAM, &mut out, tables, mode, &failed, |_| {
                attempted = true;
                Ok(())
            }).unwrap();
            assert!(!attempted);
            assert_eq!(out, bc4_blocks());
        }
    }

    #[test]
    fn bcpack_decoder_unwind_does_not_mask_an_invalid_stream() {
        with_test_tables();
        let tables = bcpack_tables().unwrap();
        let failed = AtomicBool::new(false);
        let mut out = [0xaa; 16];
        let short = &BC4_STREAM[..10];
        let mut expected = out;
        let error = bcpack::decode(4, short, &mut expected, tables).unwrap_err();
        let result = unpack_bc_with(4, short, &mut out, tables, BcMode::Wide, &failed, |_| {
            panic!("synthetic wide decoder failure")
        });
        assert!(failed.load(Ordering::Relaxed));
        assert_eq!(result, Err(error));
        assert_eq!(out, expected);
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(
            queue,
            &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88),
        );
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn a_closed_queue_completes_nothing() {
        let (_dir, file) = file_with(&pattern(64));
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x40);
        void(queue, 0x30);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(result(array, 0), E_PENDING);
        assert_eq!(out, [0; 16]);
    }

    #[test]
    fn physical_page_destinations() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()),
            1
        );
        // Where the title would see them: a reservation of 64 KiB pages.
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(
            xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()),
            mapped
        );

        let plain = pattern(100);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            pages.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        r.page_offset = (PAGE - 40) as u64; // across the page boundary
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        // SAFETY: both pages are mapped read-write.
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE - 40), 100) };
        assert_eq!(seen, plain);
    }
    #[test]
    fn a_page_list_filled_after_its_request_starts() {
        use crate::modules::xmem;
        let (mut given, mut page) = (1usize, [0usize; 1]);
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut given, page.as_mut_ptr()),
            1
        );
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(xmem::XMemMapPhysicalPages(mapped, 1, page.as_ptr()), mapped);

        // The title's list, still empty when the request is submitted.
        let list = Box::leak(Box::new([0usize; 1]));
        let at = std::ptr::from_mut(list) as usize;
        let plain = pattern(4096);
        let (queue, array) = (new_queue(1), status_array(1));
        let r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            list.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        let number = page[0];
        let filler = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            // SAFETY: the leaked list, alive for the whole test.
            unsafe { std::ptr::write_volatile(at as *mut usize, number) };
        });
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        filler.join().unwrap();
        // SAFETY: the page is mapped read-write.
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), plain.len()) };
        assert_eq!(seen, plain);
    }

    #[test]
    fn a_page_list_never_filled_fails_its_request() {
        let list = [0usize; 1];
        let plain = pattern(4096);
        let (queue, array) = (new_queue(1), status_array(1));
        let r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            list.as_ptr().cast_mut().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), E_INVALIDARG);
    }
    #[test]
    fn a_queue_that_submits_itself_holds_reads_into_pages() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(1).cast::<Instance<StatusArray>>();
        read(&mut l, 0, PAGE_DESTINATION, 16);
        read(&mut l, 0, 0, 16);
        add_ref_instance(array);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Status(Status::new(array, 0)));
        l.submit_as(0, false);
        // Only the plain read starts; the status waits behind the held one.
        let plain = l.start().unwrap();
        assert_eq!(plain.request.options, 0);
        assert!(l.start().is_none());
        l.finish(&plain, Ok(()));
        assert_eq!(l.lanes[&0].held.len(), 2);
        l.submit(0);
        let paged = l.start().unwrap();
        assert_eq!(paged.request.options, PAGE_DESTINATION);
        assert!(l.lanes[&0].held.is_empty());
        assert!(!l.lanes[&0].statuses.is_empty());
        l.finish(&paged, Ok(()));
        assert!(l.lanes[&0].statuses.is_empty());
    }

    /// The sequence of Native-Victory-macOS f28024f6's test (their issue
    /// #550): two auto-submits hold a page read and two status entries
    /// while plain reads queued later run, one of them failing.
    /// Reads by (sequence number, size) in start order, the two status
    /// results, and [`Lanes::overtaken`].
    type Outcome = (Vec<(u64, u32)>, (HRESULT, HRESULT), [u64; 3]);

    fn held_auto_submits(ordered: bool) -> Outcome {
        let mut l = lanes(STAGING);
        l.ordered = ordered;
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            // SAFETY: an array we created.
            unsafe { (*array).state.entries[index as usize].store(E_PENDING, Ordering::Release) };
            Command::Status(Status::new(array, index))
        };
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        let mut started = Vec::new();
        // Batch 1 submits itself: a page read and status 0 are held, plain
        // read A runs.
        read(&mut l, 0, PAGE_DESTINATION, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        l.submit_as(0, false);
        let a = l.start().unwrap();
        started.push((a.seq, a.request.destination_size));
        l.finish(&a, Ok(()));
        assert_eq!(result(array.cast(), 0), E_PENDING);
        // Batch 2 submits itself before the title's Submit: plain read B
        // runs and fails, status 1 is held, plain read C waits.
        read(&mut l, 0, 0, 32);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        read(&mut l, 0, 0, 64);
        l.submit_as(0, false);
        let b = l.start().unwrap();
        started.push((b.seq, b.request.destination_size));
        l.finish(&b, Err(INVALID_DATA));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        // The title's Submit; then every read runs.
        l.submit(0);
        while let Some(job) = l.start() {
            started.push((job.seq, job.request.destination_size));
            l.finish(&job, Ok(()));
        }
        (started, results(), l.overtaken)
    }

    /// mac: with `VICTORY_DSTORAGE_ORDER=1` (Native-Victory-macOS
    /// f28024f6), the held page read starts ahead of plain read C, queued
    /// after it, and each status entry reports its own segment: status 0
    /// `S_OK`, status 1 plain read B's failure.
    #[test]
    fn held_auto_submits_keep_sequence_order_status_boundaries_and_errors() {
        let (started, results, overtaken) = held_auto_submits(true);
        // Sequence numbers in enqueue order: page 0, A 1, status 0 2, B 3,
        // status 1 4, C 5.
        assert_eq!(started, [(1, 16), (3, 32), (0, 16), (5, 64)]);
        assert_eq!(results, (S_OK, INVALID_DATA), "status 0 must not take segment 1's failure");
        // One Submit released one read and two status entries held behind
        // later reads.
        assert_eq!(overtaken, [1, 1, 2]);
    }

    /// mac: without the switch (as before), the held page read and status
    /// entries are numbered at the Submit: the page read starts after
    /// plain read C, and status 0 reports read B's failure while status 1,
    /// whose segment it is, reports `S_OK`. The counters see the same.
    #[test]
    fn held_auto_submits_go_behind_later_reads_without_the_switch() {
        let (started, results, overtaken) = held_auto_submits(false);
        assert_eq!(started, [(0, 16), (1, 32), (2, 64), (3, 16)]);
        assert_eq!(results, (INVALID_DATA, S_OK));
        assert_eq!(overtaken, [1, 1, 2]);
    }

    #[test]
    fn a_page_list_the_title_changes_before_its_submit() {
        use crate::modules::xmem;
        let (mut given, mut pages) = (2usize, [0usize; 2]);
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()), mapped);
        // The title's page table: still the page's previous owner when the
        // request is enqueued, the right page by its Submit.
        let mut list = [pages[0]];
        let plain = pattern(4096);
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"pages".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            list.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        enqueue(queue, &r);
        let mut out = [0u8; 16];
        enqueue(queue, &request(MEMORY_SOURCE, out.as_mut_ptr().cast(), 16, plain.as_ptr().cast(), 0, 16));
        // Half of four: the queue submitted itself. Time for a read started
        // then to land in the old page.
        std::thread::sleep(std::time::Duration::from_millis(50));
        // SAFETY: the list outlives the request, which reads it when it runs.
        unsafe { std::ptr::write_volatile(list.as_mut_ptr(), pages[1]) };
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain[..16]);
        // SAFETY: both pages are mapped read-write.
        let (first, second) = unsafe {
            (
                std::slice::from_raw_parts(mapped.cast::<u8>(), plain.len()),
                std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE), plain.len()),
            )
        };
        assert_eq!(second, plain);
        assert!(first.iter().all(|&b| b == 0), "the old page was written");
    }

    #[test]
    fn zlib_into_pages_in_place_and_across_allocations() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(
                xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
                1
            );
            pages
        };
        let (a, b) = (allocate(3), allocate(1));
        let plain = pattern(2 * PAGE + 100);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        // One allocation's pages in order (one window), then pages of two
        // (through a buffer), both from 50 bytes into the first.
        let mut destinations = [a.clone(), vec![a[0], a[1], b[0]]];
        let (queue, array) = (new_queue(1), status_array(1));
        for pages in &mut destinations {
            let mut r = request(
                ZLIB | PAGE_DESTINATION | MEMORY_SOURCE,
                pages.as_mut_ptr().cast(),
                plain.len(),
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.page_offset = 50;
            enqueue(queue, &r);
        }
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        for pages in &destinations {
            let mapped = xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                0x2000 | 0x2040_0000, // reserve, 64 KiB pages
                0,
                0x04,
            );
            assert!(!mapped.is_null());
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, pages.as_ptr()),
                mapped
            );
            // SAFETY: all three pages are mapped read-write.
            let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 3 * PAGE) };
            assert!(seen[..50].iter().all(|&b| b == 0));
            assert_eq!(seen[50..50 + plain.len()], plain);
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, std::ptr::null()),
                mapped
            );
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// A mip handle over 64 KiB of tiled bytes whose level 0 the CPU reads
    /// (256x256 BC1, 4 KiB tiles), with one read asked for.
    fn mip_handle(size: u64) -> (u64, *mut u8) {
        use victory_gpu::mips;
        let handle = mips::hand_out(&mips::Range {
            kind: mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [3, 0, 0, 0, 256, 0, 256, 1 | 1 << 16, 71, 1, 0, 0, 0, 0],
            first: 0,
            size,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let at = mips::read_into(handle, 0, size);
        mips::issued(handle);
        assert!(mips::reads_pending(handle));
        (handle, at)
    }

    fn assert_dropped(handle: u64, at: *mut u8, how: &str) {
        use victory_gpu::mips;
        assert!(!mips::reads_pending(handle), "{how}: the read lands, failed");
        assert!(mips::cpu_image(handle).is_none(), "{how}: nothing of it is there");
        assert!(matches!(mips::destination(at as usize, 64), mips::Destination::Title), "{how}: its buffer is gone");
        assert!(take_hold(&request(MEMORY_SOURCE, at.cast(), 64, std::ptr::null(), 0, 64)).is_none(), "{how}: its hold is taken");
        mips::release(handle);
    }

    /// Reads into a mip handle's buffer, raw and inflated (a file's twice: the
    /// second time from the inflate cache where `VICTORY_DSTORAGE_INFLATE_CACHE`
    /// is set), in pieces of several requests: by the time the status after
    /// them is written the level is detiled, the image's.
    #[test]
    fn a_read_into_a_mip_handle_is_detiled_before_its_status() {
        use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
        let desc = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 256,
            height: 256,
            depth_or_array: 1,
            mips: 1,
            format: 71,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        };
        let layout = Texture::new(&desc).unwrap().planes[0].layout.clone();
        let tiled = pattern(layout.size as usize);
        let mut want = vec![0u8; 512 * 64];
        layout.detile(&tiled, 0, 0, &mut want, 512, 512 * 64).unwrap();
        let half = tiled.len() / 2;
        let packed = [&tiled[..half], &tiled[half..]].map(|part| miniz_oxide::deflate::compress_to_vec_zlib(part, 6));
        let whole = [&packed[0][..], &packed[1][..]].concat();
        let (_dir, file) = file_with(&whole);
        let (from_memory, from_file, array) = (new_queue(1), new_queue(0), status_array(1));
        for how in ["raw", "inflated", "inflated again"] {
            let (handle, at) = mip_handle(layout.size);
            let queue = if how == "raw" { from_memory } else { from_file };
            for k in 0..2 {
                // SAFETY: inside the handle's buffer.
                let to = unsafe { at.add(k * half) }.cast();
                let r = if how == "raw" {
                    request(MEMORY_SOURCE, to, half, tiled[k * half..].as_ptr().cast(), 0, half)
                } else {
                    request(ZLIB, to, half, file, if k == 0 { 0 } else { packed[0].len() as u64 }, packed[k].len())
                };
                enqueue(queue, &r);
            }
            enqueue_status(queue, array, 0);
            void(queue, 0x30);
            assert_eq!(wait(array, 0), S_OK, "{how}");
            assert!(!victory_gpu::mips::reads_pending(handle), "{how}: landed before the status");
            let image = victory_gpu::mips::cpu_image(handle).unwrap_or_else(|| panic!("{how}: no image"));
            assert!(image.bytes[..] == want[..], "{how}: the level's texels");
            victory_gpu::mips::release(handle);
        }
        // A request that names a handle itself is refused, and writes nothing.
        let (handle, at) = mip_handle(layout.size);
        enqueue(from_memory, &request(MEMORY_SOURCE, handle as *mut c_void, 64, tiled.as_ptr().cast(), 0, 64));
        enqueue_status(from_memory, array, 0);
        void(from_memory, 0x30);
        assert_eq!(wait(array, 0), E_INVALIDARG);
        assert!(victory_gpu::mips::reads_pending(handle));
        enqueue(from_memory, &request(MEMORY_SOURCE, at.cast(), tiled.len(), tiled.as_ptr().cast(), 0, tiled.len()));
        enqueue_status(from_memory, array, 0);
        void(from_memory, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert!(victory_gpu::mips::cpu_image(handle).is_some());
        victory_gpu::mips::release(handle);
    }

    /// From the WinMac port (GPL-3.0): a read dropped unrun lands failed.
    #[test]
    fn closing_a_queue_lands_its_unrun_mip_reads_failed() {
        let q: QueueRef = new_queue(1).cast();
        let (handle, at) = mip_handle(1 << 15);
        enqueue_request(q, &request(MEMORY_SOURCE, at.cast(), 1 << 15, std::ptr::null(), 0, 1 << 15));
        // SAFETY: the test holds the queue.
        close_lane(unsafe { &*q }.state.id);
        assert_dropped(handle, at, "closing a queue with an unsubmitted read");

        let (handle, at) = mip_handle(1 << 15);
        enqueue_request(q, &request(MEMORY_SOURCE, at.cast(), 1 << 15, std::ptr::null(), 0, 1 << 15));
        assert_dropped(handle, at, "enqueueing onto a closed queue");

        // Submitted, and not started: the staging buffer is another's until the queue is closed.
        let q: QueueRef = new_queue(0).cast();
        // SAFETY: as above.
        let id = unsafe { &*q }.state.id;
        let scheduler = scheduler().unwrap();
        let (handle, at) = mip_handle(1 << 15);
        let all = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };
        enqueue_request(q, &request(ZLIB, at.cast(), 1 << 15, std::ptr::null(), 0, all as usize));
        {
            let mut lanes = scheduler.lock();
            lanes.submit(id);
            assert_eq!(lanes.lanes[&id].reads.len(), 1);
        }
        close_lane(id);
        scheduler.lock().staged -= 1;
        scheduler.work.notify_all();
        assert_dropped(handle, at, "closing a queue with a submitted read");
    }
}
