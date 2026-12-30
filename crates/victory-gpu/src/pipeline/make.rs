//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and Grand
//! Theft Auto VI's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is. The
//! budget is one for all the frame's threads (`super::frame_wait`), and a
//! pipeline is waited for one budget in all: one not made within it is not
//! waited for in later frames ([`wait_within`]).
//! Pipelines a draw waits for go ahead of those started early (at the
//! title's creation, because an earlier run drew them).
//!
//! Passes over the screen have workers and a longer wait of their own (see
//! [`screen`], from Belobug 18e57db): the title fills its lighting tables
//! with such draws once, at the world's first frame.
//!
//! shortcut: the budget (half a second of waiting per title frame) is a
//! guess; a pass the title runs only once and whose pipeline takes longer
//! is lost. mac: not a dispatch with `VICTORY_DISPATCH_WAIT=1`
//! ([`dispatches_wait`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::frame_wait::FrameWait;
use super::host::{GraphicsState, HostPipeline};
use super::once;
use super::short_first;
use super::screen;

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queued: Once,
    /// Whether it went into the queue of pipelines a draw waits for, and
    /// whether a worker took it (it may be in both queues).
    now: AtomicBool,
    taken: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    // A compile only wakes threads that need this pipeline. Cold shader
    // batches otherwise wake every waiter on every worker completion.
    done: (Mutex<()>, Condvar),
    /// The Metal pipeline (`VICTORY_GPU=metal`), made where `made` is.
    metal: OnceLock<Option<super::metal::MetalPipeline>>,
    /// `VICTORY_MERGE_DRAWS`: a mesh pipeline's merged-draw variant.
    merged: OnceLock<Option<super::metal::MetalPipeline>>,
    /// `VICTORY_METAL_MESH_PULL`: a mesh pipeline's pull variant.
    pull: OnceLock<Option<super::metal::PullPipeline>>,
    /// The variant for draws under a sample mask (`crate::mask_count`), and
    /// whether a worker has it to make or has tried.
    pub(super) lod: OnceLock<(super::metal::MetalPipeline, Option<super::metal::PullPipeline>)>,
    lod_asked: AtomicBool,
    pub(super) lod_refused: AtomicBool,
    /// A pass over the screen (see [`screen`]).
    screen: bool,
    /// mac: permanent decorations and lighting tables, even with vertex input or depth.
    once: once::Once,
    /// A compute program's: what waits for it is a dispatch. And whether one
    /// waited its long wait in vain ([`wait_dispatch`]), and whether the log
    /// has that one was left out ([`note_left_out`]).
    compute: bool,
    gave_up: AtomicBool,
    said_left_out: AtomicBool,
    // A late pipeline can still fail. Record the first actual loss in each state.
    said_refused: AtomicBool,
    /// Its shader named by `VICTORY_SKIP_PIPELINES`, if one is: it has no
    /// host pipeline and is never queued.
    pub(super) skipped_shader: Option<String>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw has used it yet.
    pub(crate) key: String,
    used: AtomicBool,
    /// Overlapping waits for the same pipeline cost their union, including
    /// across frame boundaries. Use one logical frame for its lifetime.
    lifetime: FrameWait,
    /// How long draws have waited for it in vain so far, in microseconds
    /// ([`wait`]: one frame's allowance in all, then it is not waited for
    /// again).
    waited_us: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Box<GraphicsState>>,
        skip_hashes: &[String],
    ) -> Pending {
        let once = once::on() && once::drawn_once(&shaders);
        Self::with_once(shaders, graphics, skip_hashes, once)
    }

    fn with_once(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Box<GraphicsState>>,
        skip_hashes: &[String],
        once: bool,
    ) -> Pending {
        let key = key(&shaders, graphics.as_deref());
        #[cfg(feature = "diagnostics")]
        log("created", &key, || {
            let state = graphics.as_ref().map(|g| g.describe()).unwrap_or_default();
            format!("{shaders:?}\t{state}")
        });
        let skipped_shader = super::skipped_shader(&shaders, skip_hashes).map(str::to_owned);
        let made = OnceLock::new();
        // Publish the completed result before the pipeline can be queued.
        if skipped_shader.is_some() {
            let _ = made.set(None);
        }
        if once {
            let over_screen = screen_pass(&shaders, graphics.as_deref());
            tracing::info!(?shaders, over_screen, "a pipeline of a draw the title makes once (VICTORY_ONE_TIME_DRAWS)");
        }
        Pending {
            screen: screen::budget().is_some() && (once || screen_pass(&shaders, graphics.as_deref())),
            once: once::Once::new(once),
            compute: shaders.first().is_some_and(|s| s.stage == "compute"),
            gave_up: AtomicBool::new(false),
            said_left_out: AtomicBool::new(false),
            said_refused: AtomicBool::new(false),
            key,
            shaders,
            graphics,
            queued: Once::new(),
            now: AtomicBool::new(false),
            taken: AtomicBool::new(false),
            made,
            done: (Mutex::new(()), Condvar::new()),
            metal: OnceLock::new(),
            merged: OnceLock::new(),
            pull: OnceLock::new(),
            lod: OnceLock::new(),
            lod_asked: AtomicBool::new(false),
            lod_refused: AtomicBool::new(false),
            skipped_shader,
            used: AtomicBool::new(false),
            lifetime: FrameWait::new(),
            waited_us: AtomicU64::new(0),
        }
    }

    // A worker publishes made before taking this lock to notify. Check
    // it under the same lock so completion cannot be missed before parking.
    fn wait_for_completion(&self, deadline: Instant) {
        let (lock, done) = &self.done;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.made.get().is_none() {
            let rest = deadline.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                break;
            }
            held = done
                .wait_timeout(held, rest)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn make(&self) {
        self.made.get_or_init(|| {
            let (started, cpu) = (Instant::now(), super::thread_cpu());
            if crate::metal::on() {
                let made = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::metal::MetalPipeline::new(&self.shaders, self.graphics.as_deref())
                })) {
                    Ok(m) => m,
                    Err(e) => {
                        let msg = e
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| e.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("?");
                        tracing::error!(shaders = ?self.shaders, panic = msg, "metal pipeline panicked");
                        None
                    }
                };
                tracing::debug!(
                    shaders = ?self.shaders,
                    ms = started.elapsed().as_millis() as u64,
                    made = made.is_some(),
                    "metal pipeline made"
                );
                let _ = self.metal.set(made);
                if super::merge_draws() && self.metal.get().is_some_and(|m| m.as_ref().is_some_and(|m| m.mesh)) {
                    let merged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        super::metal::MetalPipeline::new_merged(&self.shaders, self.graphics.as_deref())
                    }))
                    .ok()
                    .flatten();
                    tracing::debug!(shaders = ?self.shaders, made = merged.is_some(), "metal merged-draw pipeline made");
                    let _ = self.merged.set(merged);
                }
                if super::mesh_pull()
                    && let Some(Some(base)) = self.metal.get()
                    && base.mesh
                {
                    let pull = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        super::metal::PullPipeline::new(&self.shaders, self.graphics.as_deref(), base)
                    }))
                    .ok()
                    .flatten();
                    tracing::debug!(shaders = ?self.shaders, made = pull.is_some(), "metal mesh-pull pipeline made");
                    let _ = self.pull.set(pull);
                }
                if let Some(g) = self.graphics.as_deref() {
                    super::metal::note_conservative(&self.shaders, g, self.pull.get().and_then(Option::as_ref));
                }
                return None;
            }
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            #[cfg(feature = "diagnostics")]
            log_built(&self.key);
            let (user, kernel) = super::thread_cpu_since(cpu);
            tracing::debug!(
                shaders = ?self.shaders,
                ms = started.elapsed().as_millis() as u64,
                user_ms = user,
                kernel_ms = kernel,
                "pipeline made"
            );
            made
        });
        let (lock, done) = &self.done;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
        drop(_held);
        // Compile only after the normal draw is ready. Never make a draw
        // wait or disappear if the optional crossfade is unavailable.
        if crate::mask_count::enabled()
            && self.metal.get().is_some_and(Option::is_some)
            && self.shaders.iter().any(|s| s.stage == "pixel" && crate::mask_count::selected(&s.hash))
            && !self.lod_asked.swap(true, Ordering::Relaxed)
        {
            self.try_lod();
        }
    }

    fn try_lod(&self) -> bool {
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.prepare_lod()));
        if matches!(made, Ok(Some(()))) {
            return true;
        }
        self.lod_refused.store(true, Ordering::Relaxed);
        false
    }

    fn prepare_lod(&self) -> Option<()> {
        let g = self.graphics.as_deref()?;
        if g.samples.Count > 1 || self.screen || super::merge_draws() {
            return None;
        }
        let mut shaders = self.shaders.clone();
        if let Some(ps) = shaders.iter_mut().find(|s| s.stage == "pixel") {
            let bytes = ps.console_container();
            if bytes.is_empty() { return None; }
            let mut options = crate::translation_options();
            options.lod_mask = true;
            *ps = Shader::own("pixel", &bytes, options);
        } else {
            // Depth alone: a pixel stage of ours that only discards.
            shaders.push(Shader::coverage());
        }
        let base = super::metal::MetalPipeline::new(&shaders, Some(g))?;
        let bound = base.stages.iter().any(|(s, _)| s.stage == "pixel" &&
            s.translated().is_some_and(|t| t.host.user_data.iter().any(|u|
                u.root == victory_shader::native::RootType::Other(victory_shader::emit::USER_LOD_MASK))));
        if !bound { return None; }
        let pull = if base.mesh && super::mesh_pull() {
            Some(super::metal::PullPipeline::new(&shaders, Some(g), &base)?)
        } else { None };
        tracing::info!(?shaders, "metal quad coverage ready");
        self.lod.set((base, pull)).ok()
    }
}

/// The pre-build on Metal: what a run makes of `shaders` and `graphics`
/// ([`Pending::make`], the variants included), and lets go again. The bridge
/// keeps on disk what the converter and Metal's compiler made
/// (`VICTORY_METAL_CACHE`), and a run finds it there. Whether there is one.
pub(crate) fn prebuild_metal(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Box<GraphicsState>>,
) -> bool {
    let p = Pending::new(shaders, graphics, super::skip_hashes());
    p.make();
    let made = p.metal.get().is_some_and(Option::is_some);
    drop(p);
    crate::metal::memory::release_buried();
    made
}

impl Pending {
    /// mac (`super::short_first`): the bytes of its programs together, as the title gave them.
    pub(super) fn program_bytes(&self) -> usize {
        self.shaders.iter().map(|s| s.size).sum()
    }

    /// mac (`super::short_first`): whether a worker took it (it may be in a queue still).
    pub(super) fn is_taken(&self) -> bool {
        self.taken.load(Ordering::Relaxed)
    }

    /// Tests: as if a worker took it.
    #[cfg(test)]
    pub(super) fn take_for_test(&self) {
        self.taken.store(true, Ordering::Relaxed);
    }
}

/// Tests: a pipeline not made yet, of programs of `sizes` bytes.
#[cfg(test)]
pub(super) fn sized_for_test(sizes: &[usize]) -> Arc<Pending> {
    let shaders = sizes.iter().map(|&size| {
        Arc::new(Shader {
            stage: "compute",
            hash: "0123456789abcdef".into(),
            full_hash: [0; 32],
            size,
            container: Mutex::new(Vec::new()),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
            options: None,
        })
    });
    Arc::new(Pending::new(shaders.collect(), None, &[]))
}

/// Whether a pipeline is a pass over the screen (see [`screen`]): a vertex
/// shader without vertex input or depth. Mesh pipelines have no vertex input
/// either and are not meant.
fn screen_pass(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) -> bool {
    shaders.iter().any(|s| s.stage == "vertex") && graphics.is_some_and(GraphicsState::screen_pass)
}

/// What identifies a title pipeline across runs: its shader containers
/// and graphics state.
pub(crate) fn key(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for s in shaders {
        key.update(s.stage.as_bytes());
        key.update(s.hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Logs the library name of the host pipeline this thread just made or
/// loaded for `key` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn log_built(key: &str) {
    if let Some((name, loaded)) = super::library::LAST.take() {
        log("built", key, || format!("{name}\t{}", if loaded { "loaded" } else { "made" }));
    }
}

/// `VICTORY_PIPELINE_LOG=<file>` (diagnostics): a line per title pipeline
/// key created (`created`, its shaders, its state as described) and first
/// drawn or dispatched with (`used`), and its host pipeline's library name
/// once made or loaded (`built`, also from the pre-build), to compare what
/// a run creates with what the pre-build makes.
#[cfg(feature = "diagnostics")]
fn log(what: &str, key: &str, rest: impl FnOnce() -> String) {
    use std::collections::HashSet;
    use std::io::Write;
    static LOG: Mutex<Option<(std::fs::File, HashSet<String>)>> = Mutex::new(None);
    static PATH: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    let Some(path) = PATH.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_LOG")) else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if log.is_none() {
        *log = std::fs::File::create(path).ok().map(|f| (f, HashSet::new()));
    }
    let Some((file, seen)) = log.as_mut() else { return };
    if seen.insert(format!("{what} {key}")) {
        let _ = writeln!(file, "{what}\t{key}\t{}", rest());
    }
}

/// Waiting allowed per title frame, over all threads: 500 ms, or
/// `VICTORY_PIPELINE_WAIT_MS` (0 to 500). Shorter trades a frame frozen on a
/// cold compile for its draws missing until the pipeline is made.
fn budget() -> Duration {
    static MS: OnceLock<u64> = OnceLock::new();
    Duration::from_millis(*MS.get_or_init(|| {
        let ms = parse_wait_ms(std::env::var("VICTORY_PIPELINE_WAIT_MS").ok().as_deref());
        tracing::info!(ms, "VICTORY_PIPELINE_WAIT_MS: waiting allowed per frame for pipelines still being made");
        ms
    }))
}

fn parse_wait_ms(v: Option<&str>) -> u64 {
    v.and_then(|v| v.trim().parse::<u64>().ok()).map_or(500, |ms| ms.min(500))
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // Listed for an early start in later runs from its first use, made or
    // not: one a run never got made is the one it should start early.
    // Once set, used stays true. Racing first callers still need the swap
    // to elect one notifier. The OnceLocks publish the actual pipeline.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
        #[cfg(feature = "diagnostics")]
        log("used", &p.key, String::new);
    }
    if p.made.get().is_none() {
        start(p, true);
        wait(p, crate::frame::current());
    }
    p.made.get()?.as_ref()
}

/// The Metal pipeline (`VICTORY_GPU=metal`), queued on first use and waited for
/// within the per-frame budget just like [`ready`].
pub(crate) fn ready_metal(p: &Arc<Pending>) -> Option<&super::metal::MetalPipeline> {
    let _ = ready(p);
    p.metal.get()?.as_ref()
}

/// Tests: a pipeline whose Metal pipeline is `metal`, made already.
#[cfg(test)]
pub(super) fn made_for_test(shaders: Vec<Arc<Shader>>, metal: super::metal::MetalPipeline) -> Arc<Pending> {
    let p = Pending::new(shaders, None, &[]);
    let _ = (p.made.set(None), p.metal.set(Some(metal)));
    Arc::new(p)
}

/// `p`'s merged-draw variant (`VICTORY_MERGE_DRAWS`), once made.
pub(crate) fn ready_merged(p: &Arc<Pending>) -> Option<&super::metal::MetalPipeline> {
    p.merged.get()?.as_ref()
}

/// `p`'s pull variant (`VICTORY_METAL_MESH_PULL`), once made.
pub(crate) fn ready_pull(p: &Arc<Pending>) -> Option<&super::metal::PullPipeline> {
    p.pull.get()?.as_ref()
}

/// `VICTORY_LOD_MASK_ALL=1`: a draw under a sample mask uses `p`, whose
/// variant for such draws is not there. It is made by two threads of their
/// own below the title's, so that no pipeline a draw waits for stands behind
/// it; asked for once, and where it is refused the draws stay whole.
pub(super) fn want_lod(p: &Arc<Pending>) {
    use std::sync::mpsc::{Sender, channel};
    if p.lod_asked.swap(true, Ordering::Relaxed) {
        return;
    }
    static ASKED: OnceLock<Sender<Arc<Pending>>> = OnceLock::new();
    let asked = ASKED.get_or_init(|| {
        let (asked, queue) = channel::<Arc<Pending>>();
        let queue = Arc::new(Mutex::new(queue));
        for i in 0..2 {
            let queue = queue.clone();
            let spawned = std::thread::Builder::new().name(format!("victory-pipelines-mask-{i}")).spawn(move || {
                set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(p) = next else { break };
                    if !p.try_lod() {
                        tracing::info!(shaders = ?p.shaders, "no variant for draws under a sample mask; they are drawn whole");
                    }
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no worker for the variants of draws under a sample mask");
            }
        }
        asked
    });
    if asked.send(p.clone()).is_err() {
        p.lod_refused.store(true, Ordering::Relaxed);
    }
}

/// Starts making `p` now, without waiting for it.
pub(crate) fn begin(p: &Arc<Pending>) {
    if !p.shaders.is_empty() {
        start(p, false);
    }
}

/// Whether `p`'s host pipeline is made (`Some(true)`), refused or not
/// translated (`Some(false)`), or not yet (`None`); never waits.
pub(crate) fn state(p: &Pending) -> Option<bool> {
    if crate::metal::on() {
        return p.made.get().map(|_| p.metal.get().is_some_and(Option::is_some));
    }
    p.made.get().map(Option::is_some)
}

/// mac: draws and dispatches left out because their pipeline was not there
/// ([`note_left_out`]), since the last [`take_left_out`]: not made yet, and
/// refused, not translated or skipped. For the Metal frame line: what the
/// short wait for pipelines (`VICTORY_PIPELINE_WAIT_MS`, [`wait_within`])
/// costs in draws is seen nowhere else. Log only.
static LEFT_OUT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts a draw or dispatch left out for want of `p`'s pipeline, by
/// [`state`] (nothing for one that is made: the draw went for another
/// reason). The log names each compute pipeline whose dispatch was left out
/// before it was made: what the title has it write only once is missing from
/// then on.
pub(crate) fn note_left_out(p: &Pending) {
    match state(p) {
        None => {
            LEFT_OUT[0].fetch_add(1, Ordering::Relaxed);
            if !p.said_left_out.swap(true, Ordering::Relaxed) {
                if p.compute {
                    tracing::warn!(key = %p.key, shaders = ?p.shaders, "a dispatch was left out: its pipeline is not made yet");
                } else {
                    if p.used.load(Ordering::Relaxed) && super::library::request_late_history() {
                        // Pair this one notification with the queue's wait predicate.
                        // Workers never hold this queue lock during compilation or I/O.
                        let (lock, wake) = &QUEUES[usize::from(p.screen)];
                        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                        wake.notify_one();
                    }
                    tracing::warn!(
                        key = %p.key, shaders = ?p.shaders, frame = crate::frame::current(),
                        taken = p.taken.load(Ordering::Relaxed),
                        base_ready = p.metal.get().is_some_and(Option::is_some),
                        pull_ready = p.pull.get().is_some_and(Option::is_some),
                        waited_us = p.lifetime.elapsed(Instant::now()).as_micros() as u64, pending = waiting(),
                        "a draw was left out: its pipeline is not made yet"
                    );
                }
            }
        }
        Some(false) => {
            LEFT_OUT[1].fetch_add(1, Ordering::Relaxed);
            if !p.said_refused.load(Ordering::Relaxed) && !p.said_refused.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    key = %p.key, shaders = ?p.shaders, frame = crate::frame::current(),
                    compute = p.compute, skipped = p.skipped_shader.is_some(),
                    "a draw or dispatch was left out: its pipeline was refused, untranslated or skipped"
                );
            }
        }
        Some(true) => {}
    }
}

/// The draws and dispatches [`note_left_out`] counted since the last call:
/// with a pipeline not made yet, and with one refused.
pub(crate) fn take_left_out() -> [u64; 2] {
    std::array::from_fn(|i| LEFT_OUT[i].swap(0, Ordering::Relaxed))
}

/// Queues `p` for the workers: once, and once more ahead of the early
/// starts if a draw waits for it (`now`) while it is still queued.
fn start(p: &Arc<Pending>, now: bool) {
    if let Some(now) = enqueue(p, now) {
        queue(p.clone(), now);
    }
}

/// Which queue `p` goes into now (true: the one draws wait for), if any.
fn enqueue(p: &Pending, now: bool) -> Option<bool> {
    enqueue_after_accounting(p, now, || {
        PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        if p.screen {
            screen::queued();
        }
    })
}

// A racing draw may promote an early entry and finish it before the
// first thread submits it. Publish both counters before either can run.
fn enqueue_after_accounting(p: &Pending, now: bool, count: impl FnOnce()) -> Option<bool> {
    let mut first = false;
    p.queued.call_once(|| {
        count();
        first = true;
    });
    let ahead = now && !p.now.swap(true, Ordering::Relaxed);
    (first || ahead && !p.taken.load(Ordering::Relaxed)).then_some(ahead)
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    super::library::note_created(&p.key);
    if p.made.get().is_none() && !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, false);
    }
}

fn allowance(
    p: &Pending, frame: u64, started: Instant, allowed: Duration, frames: &FrameWait,
) -> Option<(u64, Duration, Duration)> {
    p.lifetime.enter_if(0, started, allowed, |_, own| {
        frames.enter_current(frame, started, allowed).map(|(f, left)| (f, left.min(own), own))
    })
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    if p.screen && wait_long(p) || p.compute && dispatches_wait() && wait_dispatch(p) {
        return;
    }
    static FRAME: FrameWait = FrameWait::new();
    wait_within(p, frame, budget(), &FRAME);
}

/// [`wait`] with the waiting a frame is `allowed` and the frames' waiting so
/// far given (`frames`); how long this thread waited.
///
/// The frame's allowance is one for all its threads, taken before the wait
/// and not counted after it (`super::frame_wait`): threads that wait side
/// by side end together. And a pipeline is waited for one allowance in all,
/// over every frame and thread: one that is still not made after that (a
/// compile that takes seconds, or never ends) is not waited for again, and
/// its draws are left out until a worker has made it, where each frame
/// waited its whole allowance for it anew before.
fn wait_within(p: &Pending, frame: u64, allowed: Duration, frames: &FrameWait) -> Duration {
    let started = Instant::now();
    let Some((frame, left, own)) = allowance(p, frame, started, allowed, frames) else {
        return Duration::ZERO;
    };
    p.wait_for_completion(started + left);
    let ended = Instant::now();
    let waited = ended.saturating_duration_since(started);
    if let Some(span) = p.lifetime.leave(0, ended)
        && p.made.get().is_none()
    {
        p.waited_us.fetch_add(span.as_micros() as u64, Ordering::Relaxed);
        if own <= waited {
            tracing::debug!(shaders = ?p.shaders, ms = allowed.as_millis() as u64, "a pipeline was not made within the waiting allowed; not waited for again");
        }
    }
    // The frame line's `pipeline_wait`: how long the frame was held up, counted
    // once for the threads that waited together.
    if let Some(held_up) = frames.leave(frame, ended)
        && crate::metal::on()
    {
        crate::metal::waits::add(crate::metal::waits::Wait::Pipeline, held_up);
    }
    waited
}

/// A screen pass's own wait (see [`screen`]): for `p`, to the end of the
/// time screen passes have before the next present. False if none is left,
/// and `p` waits as the others do.
fn wait_long(p: &Pending) -> bool {
    let presents = crate::queue::presented();
    // A one-time draw can use the same remaining window as dispatches,
    // even if an unrelated screen pass timed out. Never renew that window.
    let deadline = if p.once.waits_long() {
        screen::dispatch_deadline(presents)
    } else {
        screen::deadline(presents)
    };
    let Some(deadline) = deadline else {
        return false;
    };
    let (made, ms) = until_made(p, deadline);
    if !made {
        p.once.ran_out();
        screen::ran_out();
    }
    if ms >= 100 {
        tracing::info!(shaders = ?p.shaders, ms, made, "waited for a screen-pass pipeline");
    }
    true
}

/// Whether `p` is made and milliseconds waited. Use the screen pass
/// deadline even if scheduling delayed this thread after it was admitted.
fn until_made(p: &Pending, deadline: Instant) -> (bool, u64) {
    let started = Instant::now();
    p.wait_for_completion(deadline);
    (p.made.get().is_some(), started.elapsed().as_millis() as u64)
}

/// `VICTORY_DISPATCH_WAIT=1` (mac; off by default): a dispatch waits for its
/// pipeline as passes over the screen do, up to their time between two presents
/// ([`screen::dispatch_deadline`]), and compute pipelines are made ahead of
/// the draws'. A draw left out is missing for some frames. A dispatch may write
/// what the title does not write again: with 2 to 25 draws and dispatches left
/// out as the world came up, its palms stood without some of their fronds for
/// the rest of the run, and in no run without any left out.
fn dispatches_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_DISPATCH_WAIT") && screen::budget().is_some();
        if on {
            tracing::info!("VICTORY_DISPATCH_WAIT=1: dispatches wait for their pipelines, which are made ahead of the draws'");
        }
        on
    })
}

/// A dispatch's own wait ([`dispatches_wait`]). False if its time before the
/// next present is used up, or `p` was waited for so in vain before: then it
/// waits as a draw's pipeline does. (A compile that never ends costs one long
/// frame that way, not each.)
fn wait_dispatch(p: &Pending) -> bool {
    if p.gave_up.load(Ordering::Relaxed) {
        return false;
    }
    let Some(deadline) = screen::dispatch_deadline(crate::queue::presented()) else {
        return false;
    };
    let (made, ms) = until_made(p, deadline);
    if !made {
        p.gave_up.store(true, Ordering::Relaxed);
    }
    if ms >= 100 || !made {
        tracing::info!(shaders = ?p.shaders, ms, made, "waited for a dispatch's pipeline");
    }
    true
}

/// Pipelines for the workers: those draws wait for, then those started
/// early, each after those of dispatches that go ahead of them ([`place`]).
/// The second four are the screen passes' (see [`screen`]).
type Queues = (Mutex<[short_first::Lines; 4]>, Condvar);
static QUEUES: [Queues; 2] = [const { (Mutex::new([const { short_first::Lines::new() }; 4]), Condvar::new()) }; 2];

/// Which of a worker's four queues takes a pipeline: the first is emptied
/// first. `dispatch`: a compute one, with [`dispatches_wait`].
fn place(now: bool, dispatch: bool) -> usize {
    2 * usize::from(!now) + usize::from(!dispatch)
}

/// Hands `p` to the workers (half the logical processors, 2 to 8, and
/// [`screen::WORKERS`] for screen passes), started on first use.
fn queue(p: Arc<Pending>, now: bool) {
    static WORKERS: [OnceLock<usize>; 2] = [const { OnceLock::new() }; 2];
    let kind = usize::from(p.screen);
    let workers = *WORKERS[kind].get_or_init(|| {
        let n = if p.screen {
            tracing::info!(
                workers = screen::WORKERS,
                wait_s = screen::budget().map_or(0, |b| b.as_secs()),
                "screen-pass pipelines have workers and a wait of their own"
            );
            screen::WORKERS
        } else {
            let max_workers = if crate::metal::on() { 12 } else { 8 };
            std::thread::available_parallelism().map_or(2, |n| (n.get() * 2 / 3).clamp(2, max_workers))
        };
        let name = if p.screen { "victory-pipelines-screen" } else { "victory-pipelines" };
        (0..n)
            .filter(|i| {
                let spawned = std::thread::Builder::new()
                    .name(format!("{name}-{i}"))
                    .spawn(move || work(kind));
                if let Err(e) = &spawned {
                    tracing::warn!(error = %e, "no pipeline worker");
                }
                spawned.is_ok()
            })
            .count()
    });
    if workers == 0 {
        // No worker: made here instead.
        if !p.taken.swap(true, Ordering::Relaxed) {
            p.make();
            WAITING.fetch_sub(1, Ordering::Relaxed);
            if p.screen {
                screen::made();
            }
        }
        return;
    }
    let (lock, work) = &QUEUES[kind];
    let place = place(now, p.compute && dispatches_wait());
    // Preserve dispatch and screen precedence, including a draw that only runs once.
    // Background warmups retain the order in which the title requested them.
    let mode = if now && kind == 0 { short_first::mode() } else { short_first::Mode::Off };
    lock.lock().unwrap_or_else(|e| e.into_inner())[place].push(p, now, mode);
    work.notify_one();
}

/// `VICTORY_PIPELINE_WAITED_FAST=1`: a background worker (below normal, so
/// early starts leave the title's threads alone) makes a pipeline a draw waits
/// for at `THREAD_PRIORITY_HIGHEST` and drops back after it. A Wine thread's
/// Mach priority decides its core kind on Apple silicon. Off by default.
fn waited_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_PIPELINE_WAITED_FAST").is_ok_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_PIPELINE_WAITED_FAST: pipelines a draw waits for are made at THREAD_PRIORITY_HIGHEST");
        }
        on
    })
}

/// Sets the calling thread's Windows priority.
fn set_priority(priority: windows::Win32::System::Threading::THREAD_PRIORITY) {
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), priority);
    }
}

/// A worker: makes queued pipelines (the screen passes if `kind` is 1, else
/// the others), those draws wait for first, and saves the cache when idle
/// (first uses of pipelines made before).
fn work(kind: usize) {
    // Keep non-screen background workers below the title's threads, but leave
    // screen-pass workers (kind == 1) at normal priority on Metal to prevent
    // priority inversion while the render thread waits for a pipeline.
    if kind == 0 || !crate::metal::on() {
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::*;
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    let (lock, work) = &QUEUES[kind];
    loop {
        let next = {
            let mut queues = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(p) = queues.iter_mut().find_map(short_first::Lines::take) {
                    break p;
                }
                // A late draw can need a trailing save even when this pool
                // receives no further work. Keep normal jobs ahead of timers.
                let delay = super::library::history_idle();
                if !delay.is_zero() {
                    let (held, waited) = work
                        .wait_timeout(queues, delay)
                        .unwrap_or_else(|e| e.into_inner());
                    queues = held;
                    if !waited.timed_out() {
                        continue;
                    }
                }
                drop(queues);
                super::library::save(false);
                queues = lock.lock().unwrap_or_else(|e| e.into_inner());
            }
        };
        if next.p.taken.swap(true, Ordering::Relaxed) {
            continue; // its other queue entry
        }
        next.begins();
        let p = next.p;
        // A pipeline a draw waits for is made at THREAD_PRIORITY_HIGHEST (`waited_fast`), so the
        // below-normal worker does not keep the title's frame waiting from an efficiency core.
        let raised = kind == 0 && p.now.load(Ordering::Relaxed) && waited_fast();
        if raised {
            set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST);
        }
        p.make();
        if raised {
            set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
        }
        if p.screen {
            screen::made();
        }
        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
            drained();
        } else {
            super::library::save(false);
        }
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            screen_passes = screen::total(),
            "host pipelines all made"
        );
    }
    short_first::say(true);
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotion_waits_for_initial_accounting() {
        use std::sync::Barrier;
        let p = Pending::new(Vec::new(), None, &[]);
        let start = Barrier::new(2);
        let counted = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let demand = scope.spawn(|| {
                start.wait();
                let place = enqueue_after_accounting(&p, true, || panic!("counted twice"));
                assert!(counted.load(Ordering::Relaxed));
                place
            });
            let early = enqueue_after_accounting(&p, false, || {
                start.wait();
                assert!(!p.queued.is_completed());
                std::thread::yield_now();
                counted.store(true, Ordering::Relaxed);
            });
            assert_eq!(early, Some(false));
            assert_eq!(demand.join().unwrap(), Some(true));
        });
    }

    /// An early start is queued once; a draw waiting for it puts it ahead,
    /// once, unless a worker has taken it.
    #[test]
    fn draws_go_ahead_of_early_starts() {
        let p = Pending::new(
            Vec::new(),
            None,
            &[],
        );
        assert_eq!(enqueue(&p, false), Some(false));
        assert_eq!(enqueue(&p, false), None);
        assert_eq!(enqueue(&p, true), Some(true));
        assert_eq!(enqueue(&p, true), None);
        let q = Pending::new(
            Vec::new(),
            None,
            &[],
        );
        assert_eq!(enqueue(&q, false), Some(false));
        q.taken.store(true, Ordering::Relaxed);
        assert_eq!(enqueue(&q, true), None);
        let r = Pending::new(
            Vec::new(),
            None,
            &[],
        );
        assert_eq!(enqueue(&r, true), Some(true));
        assert_eq!(enqueue(&r, false), None);
        // Counted as waiting by `enqueue`, never handed to a worker.
        WAITING.fetch_sub(3, Ordering::Relaxed);
    }

    /// What something waits for goes first, a dispatch's ahead of a draw's;
    /// then what was started early, likewise.
    #[test]
    fn dispatches_go_ahead_of_draws() {
        assert_eq!([(true, true), (true, false), (false, true), (false, false)].map(|(now, dispatch)| place(now, dispatch)), [0, 1, 2, 3]);
    }

    #[test]
    fn short_jobs_overtake_only_inside_the_waiting_class() {
        use short_first::{Lines, Mode};
        let mut queues = [const { Lines::new() }; 4];
        for (now, dispatch, size) in [
            (false, false, 1),
            (false, true, 2),
            (true, false, 1 << 18),
            (true, false, 3),
            (true, true, 1 << 19),
        ] {
            let mode = if now { Mode::On } else { Mode::Off };
            queues[place(now, dispatch)].push(sized_for_test(&[size]), now, mode);
        }
        let order = std::iter::from_fn(|| queues.iter_mut().find_map(Lines::take))
            .map(|job| job.p.program_bytes())
            .collect::<Vec<_>>();
        assert_eq!(order, [1 << 19, 3, 1 << 18, 2, 1]);
    }

    #[test]
    fn an_unrelated_waiter_cannot_block_completion() {
        let waiting = Pending::new(Vec::new(), None, &[]);
        let ready = Pending::new(Vec::new(), None, &[]);
        let _checking = waiting.done.0.lock().unwrap();
        // A shared completion lock would serialize these two. Check
        // before calling make so a regression fails instead of hanging.
        assert!(ready.done.0.try_lock().is_ok());
        ready.make();
        assert!(until_made(&ready, Instant::now()).0);
        assert!(waiting.made.get().is_none());
    }

    /// A dispatch waits past a frame's allowance until its pipeline is made;
    /// for one that is not, once.
    #[test]
    fn a_dispatch_waits_for_its_pipeline() {
        let p = Arc::new(Pending::new(Vec::new(), None, &[]));
        let maker = {
            let p = p.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(120));
                p.make();
            })
        };
        assert!(wait_dispatch(&p));
        maker.join().unwrap();
        assert!(p.made.get().is_some() && !p.gave_up.load(Ordering::Relaxed));
        let never = Pending::new(Vec::new(), None, &[]);
        assert_eq!(until_made(&never, Instant::now() + Duration::from_millis(5)).0, false);
        never.gave_up.store(true, Ordering::Relaxed);
        assert!(!wait_dispatch(&never), "not a second time");
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(
            Vec::new(),
            None,
            &[],
        ));
        assert!(ready(&p).is_none());
        assert!(p.queued.is_completed());
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn overlapping_draws_charge_one_pipeline_wait_even_across_frames() {
        let ms = Duration::from_millis(1);
        let t = Instant::now();
        let p = Pending::new(Vec::new(), None, &[]);
        let other = Pending::new(Vec::new(), None, &[]);
        let frames = FrameWait::new();
        assert_eq!(frames.enter(1, t, 50 * ms), Some(50 * ms));
        assert_eq!(frames.leave(1, t + 37 * ms), Some(37 * ms));
        for _ in 0..4 {
            assert_eq!(allowance(&p, 1, t + 37 * ms, 50 * ms, &frames), Some((1, 13 * ms, 50 * ms)));
        }
        for _ in 0..3 {
            assert!(p.lifetime.leave(0, t + 50 * ms).is_none());
            assert!(frames.leave(1, t + 50 * ms).is_none());
        }
        assert_eq!(p.lifetime.leave(0, t + 50 * ms), Some(13 * ms));
        assert_eq!(frames.leave(1, t + 50 * ms), Some(13 * ms));
        assert!(allowance(&other, 1, t + 50 * ms, 50 * ms, &frames).is_none());
        assert_eq!(other.lifetime.elapsed(t + 51 * ms), Duration::ZERO);
        assert_eq!(allowance(&p, 2, t + 51 * ms, 50 * ms, &frames), Some((2, 37 * ms, 37 * ms)));
        assert_eq!(p.lifetime.leave(0, t + 88 * ms), Some(37 * ms));
        assert_eq!(frames.leave(2, t + 88 * ms), Some(37 * ms));
        assert!(allowance(&p, 3, t + 88 * ms, 50 * ms, &frames).is_none());
        assert_eq!(allowance(&other, 3, t + 88 * ms, 50 * ms, &frames), Some((3, 50 * ms, 50 * ms)));
        assert_eq!(other.lifetime.leave(0, t + 89 * ms), Some(ms));
        assert_eq!(frames.leave(3, t + 89 * ms), Some(ms));
    }

    /// A pipeline no worker makes (never queued here) is waited for one
    /// allowance in all, and then never again: not in a later frame, whose
    /// allowance stays whole for the others. A frame whose allowance is
    /// used up waits for no pipeline.
    #[test]
    fn a_pipeline_not_made_in_time_is_not_waited_for_again() {
        let never = || Pending::new(Vec::new(), None, &[]);
        let (stuck, other) = (never(), never());
        let frames = FrameWait::new();
        let allowed = Duration::from_millis(30);
        let waited = wait_within(&stuck, 5, allowed, &frames);
        assert!(waited >= allowed, "the whole allowance: {waited:?}");
        assert!(stuck.made.get().is_none());
        // Frame 5 has none left, for any pipeline.
        assert_eq!(wait_within(&other, 5, allowed, &frames), Duration::ZERO);
        assert_eq!(other.waited_us.load(Ordering::Relaxed), 0);
        // Frame 6 has its own, but not for the one that had its turn.
        assert_eq!(wait_within(&stuck, 6, allowed, &frames), Duration::ZERO);
        assert_eq!(frames.enter(6, Instant::now(), allowed), Some(allowed), "frame 6's allowance is untouched");
        assert!(frames.leave(6, Instant::now()).is_some());
        // No waiting allowed at all (`VICTORY_PIPELINE_WAIT_MS=0`): none.
        assert_eq!(wait_within(&other, 7, Duration::ZERO, &frames), Duration::ZERO);
    }

    /// A draw left out is counted by what its pipeline is: not made yet,
    /// or refused (here: made from no shaders); one that is made, not at all.
    #[test]
    fn draws_left_out_are_counted_by_the_pipelines_state() {
        // (Other tests count none: only these.)
        let _ = take_left_out();
        let p = Pending::new(Vec::new(), None, &[]);
        note_left_out(&p);
        note_left_out(&p);
        assert_eq!(take_left_out(), [2, 0], "not made yet");
        assert!(p.said_left_out.load(Ordering::Relaxed));
        assert!(!p.said_refused.load(Ordering::Relaxed));
        p.make();
        assert_eq!(state(&p), Some(false));
        assert!(!p.said_refused.load(Ordering::Relaxed));
        note_left_out(&p);
        assert!(p.said_refused.load(Ordering::Relaxed));
        note_left_out(&p);
        assert_eq!(take_left_out(), [0, 2], "refused");
        assert_eq!(take_left_out(), [0, 0], "taken");
    }

    /// A pipeline made while a draw waits for it ends the wait, and what
    /// the frame did not use is left for the next wait in it.
    #[test]
    fn a_wait_ends_when_the_pipeline_is_made() {
        let p = Arc::new(Pending::new(Vec::new(), None, &[]));
        let frames = FrameWait::new();
        let allowed = Duration::from_secs(20);
        let maker = {
            let p = p.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                p.make();
            })
        };
        let waited = wait_within(&p, 9, allowed, &frames);
        maker.join().unwrap();
        assert!(p.made.get().is_some());
        assert!(waited < Duration::from_secs(10), "not the whole allowance: {waited:?}");
        assert_eq!(p.waited_us.load(Ordering::Relaxed), 0, "a wait that was met is not held against it");
        let left = frames.enter(9, Instant::now(), allowed).expect("some left");
        assert!(left > Duration::from_secs(10) && left <= allowed, "{left:?}");
        assert!(frames.leave(9, Instant::now()).is_some());
    }

    /// A vertex shader with no vertex input and no depth is a pass over the
    /// screen; a mesh pipeline with the same state is not, nor is a
    /// pipeline without graphics state.
    #[test]
    fn screen_passes_are_told_apart() {
        use windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        let shader = |stage| {
            Arc::new(Shader {
                stage,
                hash: "0123456789abcdef".into(),
                full_hash: [0; 32],
                size: 0,
                container: Mutex::new(Vec::new()),
                translated: OnceLock::new(),
                spilled: OnceLock::new(),
                options: None,
            })
        };
        let mut state = GraphicsState::default();
        assert!(!state.screen_pass());
        state.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        assert!(state.screen_pass());
        assert!(screen_pass(&[shader("vertex"), shader("pixel")], Some(&state)));
        assert!(!screen_pass(&[shader("mesh"), shader("pixel")], Some(&state)));
        assert!(!screen_pass(&[shader("vertex"), shader("pixel")], None));
        assert!(!screen_pass(&[shader("compute")], None));
    }

    /// mac (`VICTORY_ONE_TIME_DRAWS`): a draw the title makes once, with
    /// depth and so no pass over the screen, whose pipeline is made after
    /// all of the frame's short wait: left out as the others are, and as a
    /// one-time draw waited for, also where a screen pass's wait has run out.
    #[test]
    fn a_one_time_draw_is_there_when_its_pipeline_takes_longer() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT;
        let shader = |stage, hash: &str| {
            Arc::new(Shader {
                stage,
                hash: hash.into(),
                full_hash: [0; 32],
                size: 0,
                container: Mutex::new(Vec::new()),
                translated: OnceLock::new(),
                spilled: OnceLock::new(),
                options: None,
            })
        };
        let shaders = [shader("vertex", "0123456789abcdef"), shader("pixel", "c0a7fe77b1862e10")];
        assert!(once::drawn_once(&shaders) && !once::drawn_once(&shaders[..1]));
        let late = budget() + Duration::from_millis(400);
        // The pipeline is made `late` after the draw asks for it; what the draw finds.
        let draw = |p: Pending, frame: u64| {
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(late);
                    let _ = p.made.set(None);
                    let _held = p.done.0.lock().unwrap_or_else(|e| e.into_inner());
                    p.done.1.notify_all();
                });
                wait(&p, frame);
                p.made.get().is_some()
            })
        };
        let pending = |once| {
            let mut state = GraphicsState::default();
            state.depth_format = DXGI_FORMAT_D32_FLOAT;
            Pending::with_once(shaders.to_vec(), Some(Box::new(state)), &[], once)
        };
        assert!(!pending(false).screen && pending(true).screen);
        assert!(!draw(pending(false), 9_000_001), "past the short wait, left out");
        assert!(draw(pending(true), 9_000_002));
        // A screen pass's wait has run out.
        screen::queued();
        screen::ran_out();
        let found = draw(pending(true), 9_000_003);
        screen::made();
        assert!(found);
    }

    /// In every build, not only with diagnostics.
    #[test]
    fn skipped_pipeline_stays_off_the_queue() {
        let hashes = crate::pipeline::parse_skip_hashes(" 0123456789ABCDEF ");
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "0123456789abcdef".into(),
            #[cfg(windows)]
            full_hash: [0; 32],
            size: 0,
            container: Mutex::new(Vec::new()),
            translated: OnceLock::new(),
            spilled: OnceLock::new(),
            options: None,
        });
        let cold = Arc::new(Pending::new(vec![shader.clone()], None, &hashes));
        let warm = Arc::new(Pending::new(vec![shader.clone()], None, &hashes));
        assert!(ready(&cold).is_none());
        crate::pipeline::library::note_used(&warm.key);
        early(&warm);
        assert_eq!(
            (
                cold.queued.is_completed(),
                warm.queued.is_completed()
            ),
            (false, false)
        );
        assert!(matches!(cold.made.get(), Some(None)));
        assert!(matches!(warm.made.get(), Some(None)));
        assert!(shader.translated.get().is_none());
    }
}

#[cfg(test)]
mod wait_ms_tests {
    #[test]
    fn parse_wait_ms() {
        assert_eq!(super::parse_wait_ms(None), 500);
        assert_eq!(super::parse_wait_ms(Some("50")), 50);
        assert_eq!(super::parse_wait_ms(Some("0")), 0);
        assert_eq!(super::parse_wait_ms(Some("9000")), 500);
        assert_eq!(super::parse_wait_ms(Some("x")), 500);
    }
}
