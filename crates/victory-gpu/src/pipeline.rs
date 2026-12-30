//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! the title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex or mesh plus pixel pipelines from streams and
//! compute pipelines get host pipelines; amplification, tessellation and
//! geometry stages, and the plain graphics description, keep their
//! containers only. The 32-byte packet after the header stays zero: titles
//! only copy it inline, which our null command-list limits keep from
//! running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
#[cfg(any(windows, test))]
use std::sync::OnceLock;
#[cfg(windows)]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;
#[cfg(any(windows, test))]
use crate::shader_cache::MissingSource;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    #[cfg(windows)]
    full_hash: [u8; 32],
    /// The container's length, as logged once its bytes are gone.
    size: usize,
    /// Released after translation unless an experimental mesh/pixel pair may need it.
    #[cfg(any(windows, test))]
    container: Mutex<Vec<u8>>,
    /// Its full BLAKE3 once the container is on disk instead
    /// (`VICTORY_SPILL_SHADERS`, [`spill`]).
    #[cfg(windows)]
    spilled: OnceLock<[u8; 32]>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// Per-variant translation settings for the BVH builder and the
    /// optional pixel coverage pipeline.
    #[cfg(windows)]
    options: Option<victory_shader::emit::Options>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut created = false;
    let shader = {
        let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
        shaders
            .get_or_insert_with(HashMap::new)
            .entry(*full.as_bytes())
            .or_insert_with(|| {
                created = true;
                // The programs the ambient stand-in follows are known by
                // name (`crate::ambient`; nothing while it is off).
                #[cfg(windows)]
                crate::ambient::note_program(&full.to_hex()[..16], bytes);
                // So are the ray passes `VICTORY_RAY_SKIP` leaves out
                // (`crate::ray_skip`; nothing while it is off).
                #[cfg(windows)]
                crate::ray_skip::note_program(stage, &full.to_hex()[..16], bytes);
                // mac: the program `VICTORY_ALPHA_LIGHT` works after
                // (`crate::alpha_light`; nothing while it is off).
                #[cfg(windows)]
                crate::alpha_light::note_program(stage, &full.to_hex()[..16], bytes);
                // mac: upscaler programs (`crate::render_size`; nothing
                // while `VICTORY_RENDER_SIZE_LOG` is off).
                #[cfg(windows)]
                crate::render_size::note_program(stage, &full.to_hex()[..16], bytes);
                Arc::new(Shader::with_hash(stage, bytes, full))
            })
            .clone()
    };
    // Written outside the lock every pipeline creation takes.
    #[cfg(windows)]
    if created {
        // With the frame recorder asked for (`VICTORY_RECORD`), the
        // container is kept beside its captures, so that a replay can
        // translate it again (one look at a flag without it).
        crate::replay::record::container(&full.to_hex()[..16], bytes);
        spill(&shader, &shader.full_hash);
    }
    #[cfg(not(windows))]
    let _ = created;
    shader
}

/// Folder for shader containers kept on disk until translated
/// (`VICTORY_SPILL_SHADERS=1`): the title passes tens of thousands of
/// distinct containers and draws with a few hundred, and holding them all
/// was ~700 MB of an 8 GB Mac's memory (#135).
#[cfg(windows)]
static SPILL_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

/// The file a container with BLAKE3 `full` is kept in.
#[cfg(windows)]
fn spill_path(dir: &std::path::Path, full: &[u8; 32]) -> std::path::PathBuf {
    let hex = blake3::Hash::from(*full).to_hex();
    dir.join(&hex[..2]).join(format!("{hex}.bin"))
}

/// Moves `shader`'s container to disk if spilling is on: written under a
/// temporary name and renamed, so a file found there is whole; one already
/// there from an earlier run is kept.
#[cfg(windows)]
fn spill(shader: &Shader, full: &[u8; 32]) {
    if let Some(dir) = SPILL_DIR.get() {
        spill_to(dir, shader, full);
    }
}

/// [`spill`] into `dir`.
#[cfg(windows)]
fn spill_to(dir: &std::path::Path, shader: &Shader, full: &[u8; 32]) {
    let path = spill_path(dir, full);
    use std::io::{Seek, SeekFrom};
    // Asking for metadata on a pipeline worker can hang Wine (see read_file).
    let there = std::fs::File::open(&path)
        .and_then(|mut file| file.seek(SeekFrom::End(0)))
        .is_ok_and(|n| n == shader.size as u64);
    // Another pipeline may have translated the shared shader since it
    // entered SHADERS. Never persist bytes already released by a translator.
    let mut container = shader.container.lock().unwrap_or_else(|e| e.into_inner());
    if container.is_empty() || shader.translated.get().is_some() {
        return;
    }
    if !there {
        let Some(shard) = path.parent() else { return };
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let ok = crate::make_dir(shard).is_ok()
            && std::fs::write(&tmp, &*container).is_ok()
            && std::fs::rename(&tmp, &path).is_ok();
        if !ok {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
    }
    // Publish the file identity under the same lock used to read the bytes.
    // A first translation must see either the container or its backing file.
    let _ = shader.spilled.set(*full);
    *container = Vec::new();
}

impl Shader {
    fn new(stage: &'static str, bytes: &[u8]) -> Shader {
        Self::with_hash(stage, bytes, blake3::hash(bytes))
    }

    fn with_hash(stage: &'static str, bytes: &[u8], digest: blake3::Hash) -> Shader {
        // mac: the one program `VICTORY_ROAD_NORMAL_BIAS` changes keeps its
        // changed container and that one's full hash (what is translated, cached
        // and spilled goes by it) under the title's short one.
        #[cfg(any(windows, test))]
        let kept = crate::road_normals::container(bytes, &digest);
        Shader {
            stage,
            hash: digest.to_hex()[..16].to_owned(),
            #[cfg(windows)]
            full_hash: match &kept {
                std::borrow::Cow::Borrowed(_) => *digest.as_bytes(),
                std::borrow::Cow::Owned(changed) => *blake3::hash(changed).as_bytes(),
            },
            #[cfg(any(windows, test))]
            size: kept.len(),
            #[cfg(not(any(windows, test)))]
            size: bytes.len(),
            #[cfg(any(windows, test))]
            container: Mutex::new(kept.into_owned()),
            #[cfg(windows)]
            spilled: OnceLock::new(),
            #[cfg(windows)]
            translated: OnceLock::new(),
            #[cfg(windows)]
            options: None,
        }
    }

    /// A shader of its own (not shared by hash with other pipelines),
    /// translated as `options` say (BVH builder or LOD coverage).
    #[cfg(windows)]
    fn own(stage: &'static str, bytes: &[u8], options: victory_shader::emit::Options) -> Arc<Shader> {
        Arc::new(Shader {
            options: Some(options),
            ..Shader::new(stage, bytes)
        })
    }

    /// The pixel stage of ours a pipeline without one has in its variant for
    /// draws under a sample mask (`victory_shader::emit::coverage_ps`): one
    /// for all of them.
    #[cfg(windows)]
    fn coverage() -> Arc<Shader> {
        static ONE: OnceLock<Arc<Shader>> = OnceLock::new();
        ONE.get_or_init(|| {
            let host = victory_shader::emit::coverage_ps();
            let shader = Shader { hash: COVERAGE.to_owned(), ..Shader::new("pixel", b"") };
            let _ = shader.translated.set(Some(Translated { host, used: Vec::new(), format: false }));
            Arc::new(shader)
        })
        .clone()
    }

    /// Whether it is [`Shader::coverage`] and not one of the title's.
    #[cfg(windows)]
    fn is_coverage(&self) -> bool {
        self.hash == COVERAGE
    }

    #[cfg(all(test, windows))]
    pub(crate) fn for_test(stage: &'static str, translated: Translated) -> Arc<Shader> {
        let shader = Shader::new(stage, b"");
        let _ = shader.translated.set(Some(translated));
        Arc::new(shader)
    }
}

/// [`Shader::coverage`]'s name in the log, in the place of a hash.
#[cfg(windows)]
const COVERAGE: &str = "quad coverage";

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    /// Whether its console code reads or writes a buffer with a format
    /// (`buffer_*_format_*`, `tbuffer_*`): the native copy would need the
    /// typed view's texture, which the mirror does not give (#35).
    pub(crate) format: bool,
}

#[cfg(windows)]
impl Shader {
    /// The title's container, while it is kept or from disk; empty if gone.
    fn console_container(&self) -> Vec<u8> {
        let mut c = self.container.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if c.is_empty()
            && let (Some(full), Some(dir)) = (self.spilled.get(), SPILL_DIR.get())
        {
            c = crate::read_file(&spill_path(dir, full)).unwrap_or_default();
        }
        c
    }

    /// mac (`VICTORY_METAL_AB=rcp` and `=loops`, `crate::mac_switches::ab_second`):
    /// compute program `self` translated with the switch the run's halves
    /// differ by, which its plain translation is made without. `None` where
    /// the switch changes nothing in it.
    pub(crate) fn translate_second(&self, which: crate::mac_switches::Second) -> Result<Option<victory_shader::emit::HostShader>, String> {
        let container = self.console_container();
        if container.is_empty() {
            return Err("its container is gone".into());
        }
        let mut options = self.options();
        match which {
            crate::mac_switches::Second::Rcp => options.rcp_fast = true,
            crate::mac_switches::Second::Loops => options.loop_constants = true,
            crate::mac_switches::Second::NoFence => options.own_reads = true,
            crate::mac_switches::Second::Slots => options.halves_site_slots = true,
            crate::mac_switches::Second::Bounds => options.store_guard_all = true,
        }
        let made = crate::shader_cache::host_shader_with(&container, options).0?;
        let first = self.translated().ok_or("it has no first translation")?;
        Ok((made.dxil != first.host.dxil).then_some(made))
    }

    /// What it is translated with: its own options or this run's, and with
    /// what hangs on its stage.
    fn options(&self) -> victory_shader::emit::Options {
        let mut options = self.options.unwrap_or_else(crate::translation_options);
        options.decided_selects |= crate::mac_switches::decided_selects_for(&self.hash);
        options.lds_order |= crate::mac_switches::lds_order_for(&self.hash);
        crate::shader_cache::first_options(self.stage == "compute", &self.hash, options)
    }

    /// mac (`VICTORY_METAL_RECT_VERTEX=1`): vertex program `self` translated to
    /// complete rectangle lists by itself
    /// (`victory_shader::emit::Options::rect_vertices`); `None` where it is not
    /// a program for that.
    pub(crate) fn translate_rectangles(&self) -> Result<Option<victory_shader::emit::HostShader>, String> {
        let container = self.console_container();
        if container.is_empty() {
            return Err("its container is gone".into());
        }
        let options = self.options();
        let made = crate::shader_cache::host_shader_with(&container, victory_shader::emit::Options { rect_vertices: true, ..options }).0?;
        let first = self.translated().ok_or("it has no first translation")?;
        Ok((made.dxil != first.host.dxil).then_some(made))
    }

    /// The translation, made on first use (or taken from the cache); a
    /// shader that does not translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let (started, cpu) = (std::time::Instant::now(), thread_cpu());
                let (done, cached) = {
                    let mut container = self.container.lock().unwrap_or_else(|e| e.into_inner());
                    if container.is_empty()
                        && let (Some(full), Some(dir)) = (self.spilled.get(), SPILL_DIR.get())
                    {
                        *container = crate::read_file(&spill_path(dir, full)).unwrap_or_default();
                    }
                    let _ = victory_shader::emit::code_table_loads();
                    let _ = victory_shader::emit::halves_order_sites();
                    let done = translate(&container, Some(self.options()));
                    note_code_table_loads(&self.hash, &done);
                    note_halves_order(&self.hash, &done);
                    // After the translation, not before: if it panics, the
                    // bytes are still there for the next try.
                    // And, with the draw merge, every mesh and pixel shader's:
                    // their merged variants are translated from it.
                    let keep = (self.stage == "pixel" && crate::mask_count::covers(&container))
                        || (link_mesh_outputs() && done.0.as_ref().is_ok_and(|t| {
                        self.stage == "pixel"
                            || (self.stage == "mesh"
                                && victory_shader::emit::mesh_outputs(&t.host.dxil)
                                    .is_some_and(|o| o.bytes() > link_mesh_over()))
                    })) || (merge_draws() && done.0.is_ok() && matches!(self.stage, "mesh" | "pixel"))
                        // mac: and, with the mesh pull, a mesh shader's whose
                        // compute form is translated from it (`translate_pull`;
                        // with `VICTORY_METAL_MESH_PULL_MORE=clip` one with
                        // clip distances too).
                        || (mesh_pull()
                            && self.stage == "mesh"
                            && done.0.as_ref().is_ok_and(|t| victory_shader::emit::mesh_pullable_with(&t.host.dxil, pull_more().0)))
                        // mac: and a compute shader's translated a second way
                        // for the halves of a run ([`translate_second`]).
                        || (self.stage == "compute" && crate::mac_switches::ab_second().is_some() && done.0.is_ok())
                        // mac: and a vertex shader's, which may be one of
                        // rectangle lists ([`Shader::translate_rectangles`]).
                        || (self.stage == "vertex" && crate::mac_switches::rect_vertex() && done.0.is_ok());
                    if !keep {
                        *container = Vec::new();
                    }
                    done
                };
                let ms = started.elapsed().as_millis() as u64;
                let (user_ms, kernel_ms) = thread_cpu_since(cpu);
                match &done {
                    Ok(t) => {
                        tracing::info!(
                            stage = self.stage,
                            hash = %self.hash,
                            user_data = t.host.user_data.len(),
                            samplers = t.host.samplers.len(),
                            cached,
                            ms,
                            user_ms,
                            kernel_ms,
                            "shader translated"
                        );
                        crate::mac_switches::walk_copies_met(&self.hash, cached, &t.host.dxil);
                        // D3DMetal makes such a pipeline and marks it a no-op:
                        // its draws are dropped without an error (#132).
                        use victory_shader::emit::{METAL_MESH_OUTPUT_BYTES, mesh_outputs};
                        if let Some(o) = mesh_outputs(&t.host.dxil)
                            .filter(|o| o.bytes() > METAL_MESH_OUTPUT_BYTES)
                            .filter(|_| crate::under_wine())
                        {
                            tracing::warn!(
                                hash = %self.hash,
                                bytes = o.bytes(),
                                limit = METAL_MESH_OUTPUT_BYTES,
                                vertices = o.vertices,
                                primitives = o.primitives,
                                vertex_components = o.vertex_components,
                                primitive_components = o.primitive_components,
                                "mesh shader outputs exceed Metal's limit; its draws are likely dropped"
                            );
                        }
                    }
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        cached,
                        ms,
                        user_ms,
                        kernel_ms,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }
}

/// Mac (`VICTORY_CODE_TABLE_LOADS`): a program that loads from its own
/// constant table through a buffer descriptor is named once, when it is
/// translated (not when its translation comes from the cache): without the
/// switch such a load is a missing value (LakshanSivakumar/Native-Victory-macOS
/// 578eb743, a display LUT of one value).
#[cfg(windows)]
fn note_code_table_loads(
    hash: &impl std::fmt::Display,
    done: &(Result<Translated, String>, bool),
) {
    let loads = victory_shader::emit::code_table_loads();
    if loads > 0 {
        tracing::info!(
            hash = %hash,
            loads,
            read = crate::mac_switches::code_table_loads(),
            translated = done.0.is_ok(),
            "a buffer load through a descriptor around the code's constant table (VICTORY_CODE_TABLE_LOADS=1 reads it)"
        );
    }
}

/// Mac (trustno1 #2421, `victory_shader::emit::halves_order_sites`): a
/// wave64 compute program of more than 32 threads that loads a UAV after a
/// UAV store with no group barrier between is named once, when it is
/// translated (not when its translation comes from the cache): the
/// console's lockstep orders that, 32-lane host waves do not. `barriers`:
/// group barriers that order it (`VICTORY_HALVES_ORDER=1` places them);
/// `unordered`: loads in divergent code no barrier can order. Addresses are
/// not looked at, so it is an upper bound on the programs that race.
#[cfg(windows)]
fn note_halves_order(hash: &impl std::fmt::Display, done: &(Result<Translated, String>, bool)) {
    if let Some([barriers, unordered]) = victory_shader::emit::halves_order_sites() {
        tracing::info!(
            hash = %hash,
            barriers,
            unordered,
            translated = done.0.is_ok(),
            "UAV order across 32-lane halves: a load after another lane's store with no barrier between"
        );
    }
}

/// This thread's processor time so far, user and kernel, in 100 ns units.
#[cfg(windows)]
fn thread_cpu() -> (u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: four times of our own thread into our own variables.
    unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) };
    let v = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    (v(user), v(kernel))
}

/// This thread's processor time since `then` ([`thread_cpu`]): user and
/// kernel milliseconds. Against the wall time, it tells work from waiting
/// (for a processor, a lock, the disk).
#[cfg(windows)]
fn thread_cpu_since(then: (u64, u64)) -> (u64, u64) {
    let now = thread_cpu();
    ((now.0 - then.0) / 10_000, (now.1 - then.1) / 10_000)
}

/// The translation, and whether it came from the cache.
#[cfg(windows)]
fn translate(
    container: &[u8],
    options: Option<victory_shader::emit::Options>,
) -> (Result<Translated, String>, bool) {
    let (host, cached) = match options {
        Some(options) => crate::shader_cache::host_shader_with(container, options),
        None => crate::shader_cache::host_shader(container),
    };
    (host.and_then(|host| with_resources(container, host)), cached)
}

#[cfg(windows)]
fn with_resources(
    container: &[u8],
    host: victory_shader::emit::HostShader,
) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let program = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| {
                matches!(
                    p.stage,
                    HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
                )
            }),
        None => None,
    };
    let format = program.as_ref().is_some_and(|p| reads_formats(&p.code));
    let used = program.map(|p| p.used).unwrap_or_default();
    Ok(Translated { host, used, format })
}

/// Whether console code has a buffer access with a format; code that
/// does not decode counts as having one.
pub(crate) fn reads_formats(code: &[u8]) -> bool {
    victory_shader::gfx10::decode(code).map_or(true, |all| {
        all.iter().filter_map(|i| i.name()).any(|n| {
            n.starts_with("tbuffer_") || (n.starts_with("buffer_") && n.contains("_format_"))
        })
    })
}

#[cfg(windows)]
fn link_mesh_outputs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // On by default under Wine (D3DMetal): an over-limit mesh pipeline there
    // is made, draws nothing and its submission never completes (#172).
    // mac: and whenever the rows of a linked pair are merged
    // (`merge_mesh_rows`), which is a way of linking.
    *ON.get_or_init(|| {
        merge_mesh_rows() != 0
            || match std::env::var_os("VICTORY_LINK_MESH_OUTPUTS") {
                Some(v) => crate::switch::value_is_on(Some(&v)),
                None => crate::under_wine(),
            }
    })
}

/// macOS port, `VICTORY_MERGE_MESH_ROWS`: a linked mesh and pixel pair also
/// gets each output row that holds several elements as one element (1), or
/// every row as a whole `float4` (2), or as 1 with the rows reordered (3), or
/// as 3 with the clip and cull distances in the last registers (4, a test),
/// or as 4 with the three-component rows first, `float4` rows last (5, a test),
/// or in the order that is smallest by the measured rule, with components
/// the pixel shader never reads left out of the elements around them (6),
/// or as 6 with the clip distances the mesh program writes as a constant
/// that is not negative, which clip nothing, left out (8, exact: the last
/// two ground pairs then fit with the clipper), or as 8 with the clip
/// distances of a pair still over Metal's limit passed as an ordinary
/// element that the pixel shader discards by (7, not exact, and costly
/// where it applies: such a pixel shader loses its early depth test);
/// see `victory_shader::emit::translate_linked`.
#[cfg(windows)]
pub(crate) fn merge_mesh_rows() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        // On under D3DMetal, whose limit this is for, at level 8: the
        // measured smallest order, and clip distances a mesh program writes
        // as a constant that clips nothing left out of the pair. Exact; all
        // four pairs that were no-ops draw, with the early depth test kept
        // (run 26 November 17:47: no size error, 270 to 350 ms of GPU time
        // in the prison yard, as at level 6). `=7` adds a pixel-shader clip
        // for a pair still over the limit (none now), `=6` is the order
        // alone, `=3` the reorder before the measured rule, `=0` off.
        let default = if crate::under_wine() { 8 } else { 0 };
        std::env::var("VICTORY_MERGE_MESH_ROWS").ok().and_then(|v| v.parse().ok()).filter(|m| *m <= 8).unwrap_or(default)
    })
}

/// The output size, as VIctory counts it, above which a mesh shader is
/// translated again with its pixel shader: Metal's limit, or with
/// `VICTORY_MERGE_MESH_ROWS` a lower mark (`VICTORY_LINK_MESH_OVER`, bytes;
/// 24576 if unset), because D3DMetal counts rows of several elements larger.
#[cfg(windows)]
pub(crate) fn link_mesh_over() -> u32 {
    static OVER: OnceLock<u32> = OnceLock::new();
    *OVER.get_or_init(|| {
        if merge_mesh_rows() == 0 {
            return victory_shader::emit::METAL_MESH_OUTPUT_BYTES;
        }
        std::env::var("VICTORY_LINK_MESH_OVER").ok().and_then(|v| v.parse().ok()).unwrap_or(24576)
    })
}

/// Whether a mesh pipeline whose outputs are still over Metal's 32 KiB after
/// linking is refused rather than made. On by default under Wine: on
/// D3DMetal (3.0 and 4.0 beta 3) such a pipeline hangs the queue for good,
/// and the title's watchdog then ends the run (#172). Its draws are
/// dropped instead. `VICTORY_MESH_OVER_LIMIT=1` makes it anyway.
#[cfg(windows)]
pub(crate) fn refuse_over_limit_mesh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("VICTORY_MESH_OVER_LIMIT") {
        Some(v) => !crate::switch::value_is_on(Some(&v)),
        None => crate::under_wine(),
    })
}

// Several workers can request the same pair or pull program for different
// pipeline states. Share the disk lookup, translation and any refusal. Only
// the slot lookup holds the map lock, so unrelated keys remain independent.
#[cfg(any(windows, test))]
type VariantSlot<T> = (OnceLock<Option<T>>, Mutex<()>);

#[cfg(any(windows, test))]
type VariantSlots<K, T> = Mutex<HashMap<K, Arc<VariantSlot<T>>>>;

#[cfg(any(windows, test))]
fn variant<K: Eq + std::hash::Hash, T: Clone>(
    slots: &VariantSlots<K, T>,
    key: K,
    build: impl FnOnce() -> Result<Option<T>, MissingSource>,
) -> Option<T> {
    let cell = {
        let mut slots = slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.entry(key).or_default();
        if let Some(hit) = slot.0.get() {
            return hit.clone();
        }
        slot.clone()
    };
    // OnceLock::get_or_try_init is not stable on the workspace toolchain.
    // Retry unavailable inputs, but publish a real refusal as None.
    let (ready, guard) = cell.as_ref();
    let _held = guard.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = ready.get() { return hit.clone(); }
    let result = build().ok()?;
    ready.get_or_init(|| result).clone()
}

#[cfg(windows)]
#[derive(Clone)]
struct LinkedPair {
    mesh: Arc<Shader>,
    pixel: Option<Arc<Shader>>,
}

#[cfg(any(windows, test))]
type LinkedKey = ([u8; 32], Option<[u8; 32]>);

/// A transition uses the same two console containers as the ordinary draw.
/// Its pixel stage also consumes USER_LOD_MASK and may discard before depth
/// writes. Keep both successes and failures separate in the in-memory cache.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct LinkedVariant {
    shaders: LinkedKey,
    lod_mask: bool,
}

#[cfg(any(windows, test))]
impl LinkedVariant {
    fn new(shaders: LinkedKey, pixel: Option<&victory_shader::emit::Options>) -> Self {
        Self {
            shaders,
            lod_mask: shaders.1.is_some() && pixel.is_some_and(|options| options.lod_mask),
        }
    }

    // The disk key and the actual paired translation must use the same
    // coverage mode. Keep all other settings from the ordinary link.
    fn options(self, runtime: victory_shader::emit::Options) -> victory_shader::emit::Options {
        victory_shader::emit::Options {
            lod_mask: self.lod_mask,
            ..runtime
        }
    }
}

#[cfg(windows)]
impl Shader {
    fn with_translation(&self, translated: Translated) -> Arc<Shader> {
        let cell = OnceLock::new();
        let _ = cell.set(Some(translated));
        Arc::new(Shader {
            stage: self.stage,
            hash: self.hash.clone(),
            full_hash: self.full_hash,
            size: self.size,
            container: Mutex::new(Vec::new()),
            spilled: OnceLock::new(),
            translated: cell,
            options: self.options,
        })
    }
}

/// mac (`VICTORY_METAL_NARROW_OR=1`): `options` for a mesh shader translated
/// together with `ps`, which sets bits in pictures there as in its own
/// translation (`crate::shader_cache`, `options_of`).
#[cfg(windows)]
fn with_bits(options: victory_shader::emit::Options, ps: Option<&Shader>) -> victory_shader::emit::Options {
    let narrow_or = crate::mac_switches::narrow_or()
        && ps.is_some_and(|p| victory_shader::emit::sets_bits_in_pictures(&p.console_container()));
    let mut options = victory_shader::emit::Options { narrow_or, ..options };
    if let Some(p) = ps {
        crate::lamp_log::material_options(&p.hash, &mut options);
    }
    options
}

/// Re-translates a mesh shader together with its paired pixel shader (if any)
/// so arbitrary mesh outputs unread by the pixel shader are pruned under
/// Metal's 32 KiB mesh output limit (`victory_shader::emit::METAL_MESH_OUTPUT_BYTES`).
#[cfg(windows)]
pub(crate) fn translate_linked(
    ms: &Shader,
    ps: Option<&Shader>,
) -> Option<(Arc<Shader>, Option<Arc<Shader>>)> {
    static LINKED: LazyLock<VariantSlots<LinkedVariant, LinkedPair>> = LazyLock::new(Mutex::default);
    let hashes = (ms.full_hash, ps.map(|p| p.full_hash));
    let key = LinkedVariant::new(hashes, ps.and_then(|p| p.options.as_ref()));
    variant(&LINKED, key, || link_pair(ms, ps, key)).map(|pair| (pair.mesh, pair.pixel))
}

#[cfg(windows)]
fn link_pair(ms: &Shader, ps: Option<&Shader>, key: LinkedVariant) -> Result<Option<LinkedPair>, MissingSource> {
    let base = ms.translated().ok_or(MissingSource)?;
    let pixel = ps.map(|p| p.translated().map(|t| (p, t)).ok_or(MissingSource)).transpose()?;
    let options = with_bits(key.options(crate::translation_options()), ps);
    let (translated, from_cache) = crate::shader_cache::host_linked(
        &ms.full_hash,
        ps.map(|p| &p.full_hash),
        options,
        merge_mesh_rows(),
        || (ms.console_container(), ps.map(Shader::console_container)),
    )?;
    Ok(match translated {
        Ok((ms_host, ps_host)) => {
            let outputs = victory_shader::emit::mesh_outputs(&ms_host.dxil);
            let ms_bytes = outputs.map(|o| o.bytes());
            // Metal's own count (`MeshOutputs::metal_bytes`, measured):
            // what D3DMetal refuses the pipeline for when it is over.
            let metal_bytes = outputs.map(|o| o.metal_bytes());
            let mesh = ms.with_translation(Translated {
                host: ms_host,
                used: base.used.clone(),
                format: base.format,
            });
            let pixel = match (pixel, ps_host) {
                (Some((p, t)), Some(host)) => Some(p.with_translation(Translated {
                    host,
                    used: t.used.clone(),
                    format: t.format,
                })),
                _ => None,
            };
            tracing::info!(
                mesh = %ms.hash,
                pixel = ps.map_or("none", |p| p.hash.as_str()),
                bytes = ms_bytes,
                metal_bytes,
                from_cache,
                lod_mask = key.lod_mask,
                "mesh and pixel linked under 32 KiB output budget"
            );
            if metal_bytes.is_some_and(|b| b > victory_shader::emit::METAL_MESH_OUTPUT_BYTES) {
                tracing::warn!(
                    mesh = %ms.hash,
                    pixel = ps.map_or("none", |p| p.hash.as_str()),
                    metal_bytes,
                    "linked mesh outputs are over Metal's 32768 bytes: under D3DMetal the pipeline draws nothing"
                );
            }
            // An optional crossfade must never replace a drawable pair
            // with a mesh that Metal will silently drop.
            let fits = metal_bytes.is_some_and(|b| b <= victory_shader::emit::METAL_MESH_OUTPUT_BYTES);
            (!key.lod_mask || fits).then_some(LinkedPair { mesh, pixel })
        }
        Err(e) => {
            tracing::warn!(
                mesh = %ms.hash,
                pixel = ps.map_or("none", |p| p.hash.as_str()),
                error = %e,
                lod_mask = key.lod_mask,
                "linked mesh/pixel translation failed"
            );
            None
        }
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// Whether it is one of the title's acceleration-structure builder's
    /// ([`builder`]).
    #[cfg(windows)]
    builder: bool,
    /// A builder pipeline's form for dispatches counted in threads
    /// (`VICTORY_BVH_BUILDER=1`, [`builder::forms`]); None otherwise.
    #[cfg(windows)]
    threads: Option<builder::ThreadForm>,
    /// What its programs are to the ambient stand-in ([`crate::ambient`]):
    /// bits, 0 for nothing (always while the stand-in is off).
    #[cfg(windows)]
    ambient: u8,
    /// Which ray passes `VICTORY_RAY_SKIP` leaves out it is, by bits
    /// ([`ray_pass_left_out`]): 0 for none (always while it is off, unless
    /// `VICTORY_AB` flips it: then what either side leaves out; and for the
    /// programs the ambient stand-in works after).
    #[cfg(windows)]
    ray_pass: u8,
    /// mac: whether its program is the one `VICTORY_ALPHA_LIGHT` works
    /// after ([`alpha_light`]; always false while it is off).
    #[cfg(windows)]
    alpha_light: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.size, hash = %shader.hash, "first bind");
    }
}

/// mac (`VICTORY_MASK_COUNT`, `crate::mask_count`): the hash of `this`'s
/// `stage` shader as the pipeline lines print it, as a number; `None` for a
/// null pipeline or a stage it does not have.
pub(crate) fn stage_hash(this: This, stage: &str) -> Option<u64> {
    if this.is_null() {
        return None;
    }
    let shader = pipeline(this).shaders.iter().find(|s| s.stage == stage)?;
    u64::from_str_radix(&shader.hash, 16).ok()
}

/// The host pipeline of a title pipeline; `None` if it is skipped, one of its
/// shaders does not translate, the host refuses it, or it is still being made
/// (its first use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Return both variants together. Never pair a newly arrived pull shader
/// with the bindings of a draw already recorded with the base shader.
/// With `VICTORY_LOD_MASK_ALL=1` a variant not there is asked for.
#[cfg(windows)]
pub(crate) fn lod_pipeline<'a>(
    this: This, geometry: bool, rect: bool,
) -> Option<&'a (metal::MetalPipeline, Option<metal::PullPipeline>)> {
    if this.is_null() { return None; }
    let host = &pipeline(this).host;
    let lod = host.lod.get();
    if lod.is_none() && crate::mask_count::all() {
        make::want_lod(host);
    }
    let available = lod.map(|pair| (pair.0.geometry.is_some(), pair.0.rect_vertex.is_some()));
    let refused = lod.is_none() && host.lod_refused.load(std::sync::atomic::Ordering::Relaxed);
    let binding = crate::mask_count::drawn(available, geometry, rect, refused);
    host.observed_lod(binding);
    if binding == crate::mask_count::Binding::Ready { lod } else { None }
}

/// Tests: a title pipeline of rectangle lists (kept for good) into a depth
/// target alone, with the vertex program of container `vertex`.
#[cfg(all(test, windows))]
pub(crate) fn rectangles_for_test(vertex: &[u8]) -> This {
    pipeline_for_test("vertex", vertex, Some(host::RECTANGLES), |_| {})
}

/// Tests: a title pipeline (kept for good) of the one program of container
/// `bytes`, a vertex program into a depth target alone for primitives of
/// `topology`, else a compute program, its Metal one as `edit` leaves it.
#[cfg(all(test, windows))]
pub(crate) fn pipeline_for_test(stage: &'static str, bytes: &[u8], topology: Option<i32>, edit: impl FnOnce(&mut metal::MetalPipeline)) -> This {
    let shaders = vec![shader(stage, bytes)];
    let state = topology.map(|kind| {
        let mut state = host::GraphicsState::default();
        state.topology.0 = kind;
        state.depth_format.0 = 40;
        state
    });
    let mut metal = metal::MetalPipeline::new(&shaders, state.as_ref()).expect("the Metal pipeline");
    edit(&mut metal);
    let made = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host: make::made_for_test(shaders.clone(), metal),
        builder: false,
        threads: None,
        ambient: 0,
        ray_pass: 0,
        alpha_light: false,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    Box::into_raw(made).cast()
}

/// The Metal pipeline of a title pipeline (`VICTORY_GPU=metal`).
#[cfg(windows)]
pub(crate) fn metal_pipeline<'a>(this: This) -> Option<&'a metal::MetalPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready_metal(&pipeline(this).host)
}

/// `VICTORY_MERGE_DRAWS`: the merged-draw variant of a mesh pipeline, once
/// made (by the worker that makes the pipeline); `None` before that, for
/// other pipelines and where it is refused.
#[cfg(windows)]
pub(crate) fn metal_merged<'a>(this: This) -> Option<&'a metal::MetalPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready_merged(&pipeline(this).host)
}

/// `VICTORY_MERGE_DRAWS=1` (Mac, a measurement while it is new): every mesh
/// pipeline also gets a variant for merged runs of draws
/// (`victory_shader::emit::Options::merged_draws`), and the bridge runs each
/// run of indirect mesh draws of one pipeline, whose user data alone change
/// between them, as one draw.
#[cfg(windows)]
pub(crate) fn merge_draws() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_MERGE_DRAWS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_MERGE_DRAWS=1: runs of indirect mesh draws run as one draw of a merged pipeline");
        }
        on
    })
}

/// `VICTORY_MERGE_DRAWS`: a mesh shader and its pixel shader translated
/// together for merged runs of draws; `None` where that fails or the mesh
/// outputs are over Metal's limit.
#[cfg(windows)]
pub(crate) fn translate_merged(
    ms: &Shader,
    ps: Option<&Shader>,
) -> Option<(Arc<Shader>, Option<Arc<Shader>>)> {
    static MERGED: LazyLock<VariantSlots<LinkedKey, LinkedPair>> = LazyLock::new(Mutex::default);
    let key = (ms.full_hash, ps.map(|p| p.full_hash));
    variant(&MERGED, key, || merge_pair(ms, ps)).map(|pair| (pair.mesh, pair.pixel))
}

#[cfg(windows)]
fn merge_pair(ms: &Shader, ps: Option<&Shader>) -> Result<Option<LinkedPair>, MissingSource> {
    let base = ms.translated().ok_or(MissingSource)?;
    let pixel = ps.map(|p| p.translated().map(|t| (p, t)).ok_or(MissingSource)).transpose()?;
    let mut options = with_bits(crate::translation_options(), ps);
    options.merged_draws = true;
    let (translated, from_cache) = crate::shader_cache::host_linked(
        &ms.full_hash,
        ps.map(|p| &p.full_hash),
        options,
        merge_mesh_rows(),
        || (ms.console_container(), ps.map(Shader::console_container)),
    )?;
    Ok(match translated {
        Ok((ms_host, ps_host)) => {
            let metal_bytes = victory_shader::emit::mesh_outputs(&ms_host.dxil).map(|o| o.metal_bytes());
            if metal_bytes.is_some_and(|b| b > victory_shader::emit::METAL_MESH_OUTPUT_BYTES) {
                tracing::info!(mesh = %ms.hash, metal_bytes, "merged draws: mesh outputs over Metal's limit; not merged");
                None
            } else {
                let mesh = ms.with_translation(Translated {
                    host: ms_host,
                    used: base.used.clone(),
                    format: base.format,
                });
                let pixel = match (pixel, ps_host) {
                    (Some((p, t)), Some(host)) => Some(p.with_translation(Translated {
                        host,
                        used: t.used.clone(),
                        format: t.format,
                    })),
                    _ => None,
                };
                tracing::debug!(mesh = %ms.hash, pixel = ps.map_or("none", |p| p.hash.as_str()), from_cache, "merged draws: pair translated");
                Some(LinkedPair { mesh, pixel })
            }
        }
        Err(e) => {
            tracing::info!(mesh = %ms.hash, pixel = ps.map_or("none", |p| p.hash.as_str()), error = %e, "merged draws: pair not translated; not merged");
            None
        }
    })
}

/// `VICTORY_METAL_MESH_PULL=1` (Mac, `VICTORY_GPU=metal`; a measurement while
/// it is new, off by default): a mesh pipeline whose mesh program writes a
/// position and elements without a system value (floats, integers) also
/// gets a pull variant (`metal::PullPipeline`): the mesh program as a
/// compute program that writes its vertices and indices to a scratch ring
/// before the pass (`victory_shader::emit::Options::mesh_pull`), and an
/// indexed draw in it of a vertex program that reads them back, with the
/// title's pixel program. An M1 or M2 has no mesh shading in its GPU: Metal
/// runs the mesh stage as a hidden compute pass before the rasteriser, at
/// about 120 us a pass and 4 us a draw besides the work
/// (`tools/macos/mesh-probe.sh pull`, `payload`). Draws without a variant
/// (clip distances, linked pairs, refused pipelines) are mesh draws as
/// before; with the converter's position invariance on ([`pull_invariant`])
/// so are draws to depth targets that passes with colour targets draw to.
#[cfg(windows)]
pub(crate) fn mesh_pull() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::metal::on() && std::env::var("VICTORY_METAL_MESH_PULL").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                invariant = pull_invariant(),
                "VICTORY_METAL_MESH_PULL=1: mesh draws run as compute before the pass and an indexed draw in it (invariant: only into depth targets no colour pass draws to; VICTORY_METAL_MSC_FLAGS without 16 lifts that)"
            );
        }
        on
    })
}

/// `VICTORY_METAL_MESH_PULL_SCOPE=all|depth|color|except-lamps|except-surfaces` (a diagnostic, default
/// `all`): which passes' mesh draws are pulled: every pass's, only those of
/// passes without a colour target (depth pre-passes, shadow maps), or only
/// those of passes with one. For telling a wrong depth from wrong
/// attributes where a picture is wrong with the pull on. 0 all, 1 depth, 2
/// colour, 3 all except vehicle emissive passes, 4 all except the
/// observed deferred material writers.
#[cfg(windows)]
pub(crate) fn pull_scope() -> u8 {
    static SCOPE: OnceLock<u8> = OnceLock::new();
    *SCOPE.get_or_init(|| {
        let scope = match std::env::var("VICTORY_METAL_MESH_PULL_SCOPE").ok().as_deref().map(str::trim) {
            Some("depth") => 1,
            Some("color" | "colour") => 2,
            Some("except-lamps") => 3,
            Some("except-surfaces") => 4,
            _ => 0,
        };
        if scope != 0 && mesh_pull() {
            tracing::info!(scope = ["all", "depth", "color", "except-lamps", "except-surfaces"][usize::from(scope)], "VICTORY_METAL_MESH_PULL_SCOPE: only these passes' mesh draws are pulled");
        }
        scope
    })
}

/// `VICTORY_METAL_MESH_PULL_MORE=<clip,linked>` (with
/// `VICTORY_METAL_MESH_PULL=1`; off by default until measured): the two
/// kinds of mesh pipeline that have no pull variant for want of the code,
/// not by their nature, get one. `clip`: a mesh program with clip distances
/// (`victory_shader::emit::Options::mesh_pull_clip`). `linked`: a pipeline
/// made of a linked pair (`metal::PullPipeline::new`). (clip, linked).
#[cfg(windows)]
pub(crate) fn pull_more() -> (bool, bool) {
    static MORE: OnceLock<(bool, bool)> = OnceLock::new();
    *MORE.get_or_init(|| {
        let list = std::env::var("VICTORY_METAL_MESH_PULL_MORE").unwrap_or_default();
        let has = |name: &str| list.split(',').any(|n| n.trim() == name);
        let more = (has("clip"), has("linked"));
        if (more.0 || more.1) && mesh_pull() {
            tracing::info!(clip = more.0, linked = more.1, "VICTORY_METAL_MESH_PULL_MORE: mesh programs with clip distances and pipelines of linked pairs get pull variants too");
        }
        more
    })
}

/// `VICTORY_METAL_PULL_ONCE=1` (with `VICTORY_METAL_MESH_PULL=1`; off by
/// default until measured): a pull variant's compute form writes each
/// thread's primitive to the ring once, not an empty one first
/// (`victory_shader::emit::Options::mesh_pull_once`).
#[cfg(windows)]
pub(crate) fn pull_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("VICTORY_METAL_PULL_ONCE").is_ok_and(|v| v.trim() == "1");
        let on = asked && mesh_pull();
        if on {
            tracing::info!("VICTORY_METAL_PULL_ONCE: pull variants' compute forms write each primitive to the ring once, not an empty one first");
        } else if asked {
            tracing::warn!("VICTORY_METAL_PULL_ONCE changes nothing without VICTORY_METAL_MESH_PULL=1");
        }
        on
    })
}

/// `VICTORY_METAL_PULL_MERGE=1` (with `VICTORY_METAL_MESH_PULL=1`; off by
/// default until measured): each pull variant also gets its compute form for
/// a run of draws (`victory_shader::emit::Options::mesh_pull_merged`), and
/// the bridge runs neighbouring pulled draws of one pipeline, whose root
/// arguments differ in their user data alone, as one dispatch. The draws in
/// the pass stay as they are, each with its own place in the ring. Made for
/// every window of `VICTORY_METAL_AB=merge`, also those without merging.
#[cfg(windows)]
pub(crate) fn pull_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = mesh_pull() && std::env::var("VICTORY_METAL_PULL_MERGE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_METAL_PULL_MERGE=1: runs of pulled draws of one pipeline run as one dispatch of its merged compute form");
        }
        on
    })
}

/// `VICTORY_METAL_MESH_PULL`: whether the bridge converts mesh and vertex
/// programs with position invariance (its compatibility flag 16, set unless
/// `VICTORY_METAL_MSC_FLAGS` gives a mask without it; `metal-bridge.sh`
/// `msc_compat_flags`). With it a mesh program fuses a multiply and its add
/// on an M1 Max where a compute form rounds both, and their depths differ
/// by a unit in the last place (`MetalTexture::depth_alone`): pulled draws
/// and mesh draws then must not share a depth target that is tested for
/// equality. Without it both round each operation, as the console does
/// (measured bit for bit on two program shapes, and clean in the title on 9
/// December with 0x487), and any pass's mesh draws may be pulled.
#[cfg(windows)]
pub(crate) fn pull_invariant() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let mask = std::env::var("VICTORY_METAL_MSC_FLAGS").ok().and_then(|v| {
            let v = v.trim().to_ascii_lowercase();
            match v.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16).ok(),
                None if v.len() > 1 && v.starts_with('0') => u64::from_str_radix(&v[1..], 8).ok(),
                None => v.parse().ok(),
            }
        });
        mask.is_none_or(|m| m & 16 != 0)
    })
}

/// `VICTORY_METAL_CONSERVATIVE=1` (Mac, with `VICTORY_METAL_MESH_PULL=1`; off
/// by default until measured): the pulled draws of a mesh pipeline whose
/// rasterizer state is conservative cover every pixel their triangles touch,
/// as the console's do and no Apple GPU can
/// (`victory_shader::emit::touched_vertex`). 1: pipelines that draw to a depth
/// target and a colour target, the scene's; 2: every such mesh pipeline. A
/// line in the log says each pipeline that asks for it and how it is drawn,
/// also those of vertex programs, which stay as they are.
#[cfg(windows)]
pub(crate) fn conservative() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = match std::env::var("VICTORY_METAL_CONSERVATIVE").ok().as_deref().map(str::trim) {
            Some("1") => 1,
            Some("2") => 2,
            _ => 0,
        };
        if level == 0 || !mesh_pull() {
            return 0;
        }
        tracing::info!(
            level,
            programs = ?conservative_programs(),
            "VICTORY_METAL_CONSERVATIVE: pulled draws of conservative pipelines cover every pixel their triangles touch"
        );
        level
    })
}

/// `VICTORY_METAL_CONSERVATIVE_GRID=1` (Mac; off by default until measured):
/// the draws that sort the title's lights and fog volumes into a grid of cells
/// reach every cell a volume touches (`victory_shader::emit::conservative_gs`;
/// `metal::volume_draw` has which draws those are). They ask for conservative
/// rasterization, which no Apple GPU has: a cell whose centre a volume misses
/// is without its light. `<across>x<down>` in place of 1 is the least size of
/// the grids, in cells: known, a volume is drawn into fewer that it does not
/// touch. That size, or `None` with the switch off.
#[cfg(windows)]
pub(crate) fn conservative_grid() -> Option<[u32; 2]> {
    static GRID: OnceLock<Option<[u32; 2]>> = OnceLock::new();
    *GRID.get_or_init(|| grid_size(&std::env::var("VICTORY_METAL_CONSERVATIVE_GRID").ok()?))
}

fn grid_size(value: &str) -> Option<[u32; 2]> {
    let value = value.trim();
    if value == "1" {
        return Some(victory_shader::emit::SMALLEST_GRID);
    }
    let (across, down) = value.split_once('x')?;
    let size = [across.parse().ok()?, down.parse().ok()?];
    size.iter().all(|n| (4..=1024).contains(n)).then_some(size)
}

/// `VICTORY_METAL_CONSERVATIVE_PROGRAMS=<hash,...>` (a diagnostic, with
/// `VICTORY_METAL_CONSERVATIVE`): mesh programs whose pipelines are drawn so
/// whatever their rasterizer state says.
#[cfg(windows)]
pub(crate) fn conservative_programs() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| {
        let list = std::env::var("VICTORY_METAL_CONSERVATIVE_PROGRAMS").unwrap_or_default();
        list.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect()
    })
}

/// `VICTORY_METAL_MESH_PULL`: the pull variant of a mesh pipeline, once made
/// (by the worker that makes the pipeline); `None` before that, for other
/// pipelines and where it is refused.
#[cfg(windows)]
pub(crate) fn metal_pull<'a>(this: This) -> Option<&'a metal::PullPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready_pull(&pipeline(this).host)
}

/// `VICTORY_METAL_MESH_PULL`: a mesh shader's compute form
/// (`victory_shader::emit::Options::mesh_pull`) and the vertex program that
/// reads what it writes.
#[cfg(windows)]
pub(crate) struct Pulled {
    pub(crate) compute: Arc<Shader>,
    /// Only sibling states using this exact translation may share the
    /// compute pipeline. Never extend the lifetime of a Metal handle.
    plain: Mutex<std::sync::Weak<metal::MetalPipeline>>,
    /// The vertex program's container (no root signature yet) and the bytes
    /// of a vertex in the scratch ring.
    pub(crate) vertex: Vec<u8>,
    pub(crate) stride: u32,
}

/// `VICTORY_METAL_MESH_PULL`: mesh shader `ms` translated as a compute
/// program with its vertex program; `None` where its outputs have no such
/// form yet, its container is gone or that fails. `merged`: the form for a
/// run of draws ([`pull_merge`]). `keep`: the lean form that writes these
/// channels of a vertex alone ([`pull_lean_reads`]; none: every channel);
/// two pixel programs that read the same runs of channels share one.
#[cfg(windows)]
pub(crate) fn translate_pull(ms: &Shader, merged: bool, keep: Option<victory_shader::emit::PullKeep>) -> Option<Arc<Pulled>> {
    type Key = ([u8; 32], bool, Option<victory_shader::emit::PullKeep>);
    static PULL: LazyLock<VariantSlots<Key, Arc<Pulled>>> = LazyLock::new(Mutex::default);
    if merged && keep.is_some() {
        return None;
    }
    variant(&PULL, (ms.full_hash, merged, keep), || pull_form(ms, merged, keep))
}

#[cfg(windows)]
fn pull_form(ms: &Shader, merged: bool, keep: Option<victory_shader::emit::PullKeep>) -> Result<Option<Arc<Pulled>>, MissingSource> {
    let base = ms.translated().ok_or(MissingSource)?;
    // A program with clip distances only with the switch, and only such a
    // program is translated with the option: the others' forms, and their
    // place in the shader cache, stay as they were.
    let plain = victory_shader::emit::mesh_pullable(&base.host.dxil);
    let clip = !plain && pull_more().0 && victory_shader::emit::mesh_pullable_with(&base.host.dxil, true);
    Ok(if !plain && !clip {
        None
    } else {
        let container = ms.console_container();
        let mut options = ms.options.unwrap_or_else(crate::translation_options);
        options.mesh_pull = true;
        options.mesh_pull_clip = clip;
        options.mesh_pull_merged = merged;
        options.pull_keep = keep;
        options.mesh_pull_once = pull_once();
        if container.is_empty() {
            tracing::info!(mesh = %ms.hash, "mesh pull: the container is gone; no pull variant");
            return Err(MissingSource);
        } else {
            let (host, from_cache) = crate::shader_cache::host_shader_with(&container, options);
            let made = host.and_then(|mut host| {
                let (stride, vertex, compute) =
                    victory_shader::emit::pull_parts(&host.dxil).ok_or_else(|| "no vertex program in the compute form".to_string())?;
                host.dxil = compute;
                Ok((with_resources(&container, host)?, vertex, stride))
            });
            match made {
                Ok((t, vertex, stride)) => {
                    tracing::debug!(mesh = %ms.hash, from_cache, stride, "mesh pull: compute form translated");
                    if keep.is_some() {
                        metal::lean_form_made();
                    }
                    Some(Arc::new(Pulled { compute: ms.with_translation(t), plain: Mutex::default(), vertex, stride }))
                }
                Err(e) => {
                    tracing::info!(mesh = %ms.hash, error = %e, "mesh pull: compute form not translated; no pull variant");
                    None
                }
            }
        }
    })
}

/// mac: `VICTORY_METAL_PULL_LEAN=<list>` (unset: none; series 4, the game
/// side's MM1 to MM3): what a pull variant's compute form is spared. `reads`:
/// it writes to the ring only the channels of a vertex the pair's pixel
/// program reads (`victory_shader::emit::Options::pull_keep`); the vertex
/// is shorter by the rest. `f16` (with `reads`; series 5, MM2,
/// [`pull_lean_f16`]): in such a form an element the console holds as 16-bit
/// floats is in the ring as its 16 bits, two channels a dword, and the
/// vertex program widens them. `once` is not made yet. With
/// `VICTORY_METAL_AB=lean` only in the lists recorded in every other 64
/// frames ([`pull_lean_halves`]), and then a pipeline has both variants;
/// without, the lean one alone where there is one. Merged draws,
/// conservative geometry and wire replay retain their original layout.
#[cfg(windows)]
pub(crate) fn pull_lean_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let list = std::env::var("VICTORY_METAL_PULL_LEAN").unwrap_or_default();
        let (reads, f16, other) = pull_lean_of(&list);
        if !other.is_empty() {
            tracing::warn!(?other, "VICTORY_METAL_PULL_LEAN: only reads and f16 are made so far; these do nothing");
        }
        if f16 && !reads {
            tracing::warn!("VICTORY_METAL_PULL_LEAN=f16 does nothing without reads: it is the lean forms that hold 16-bit elements as they are");
        }
        let on = reads && mesh_pull() && !pull_merge();
        if reads && pull_merge() {
            tracing::warn!("VICTORY_METAL_PULL_MERGE keeps the full vertex layout");
        }
        if on {
            tracing::info!(
                halves = pull_lean_halves(),
                "VICTORY_METAL_PULL_LEAN=reads: a pulled mesh program writes only the channels of a vertex its pixel program reads"
            );
        }
        on
    })
}

/// The switch's list: whether it names `reads`, whether `f16`, and the
/// names it has besides.
#[cfg(any(windows, test))]
fn pull_lean_of(list: &str) -> (bool, bool, Vec<&str>) {
    let names: Vec<&str> = list.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
    (names.contains(&"reads"), names.contains(&"f16"), names.into_iter().filter(|&n| n != "reads" && n != "f16").collect())
}

/// mac: `VICTORY_METAL_PULL_LEAN=reads,f16`: the lean forms hold the
/// console's 16-bit elements as they are (`victory_shader::emit::PullKeep`'s
/// `half`). Only with [`pull_lean_reads`]. A program whose exports write the
/// two channels of a dword apart has its lean form without it
/// (`pipeline::metal::lean_form`).
#[cfg(windows)]
pub(crate) fn pull_lean_f16() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let list = std::env::var("VICTORY_METAL_PULL_LEAN").unwrap_or_default();
        let on = pull_lean_of(&list).1 && pull_lean_reads();
        if on {
            tracing::info!("VICTORY_METAL_PULL_LEAN=f16: a lean form holds 16-bit elements as their 16 bits, two channels a dword; the vertex program widens them");
        }
        on
    })
}

/// Whether the halves of this run differ by [`pull_lean_reads`]
/// (`VICTORY_METAL_AB=lean`).
#[cfg(windows)]
pub(crate) fn pull_lean_halves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "lean"))
}

/// How a dispatch counted in threads (`DispatchX` with flag 0x20) runs
/// with the title pipeline.
#[cfg(windows)]
pub(crate) enum Counted<'a> {
    /// As groups, as before: the pipeline has no forms of the builder's
    /// (`VICTORY_BVH_BUILDER` off, or not the builder's).
    Groups,
    /// From this pipeline, in groups of this size.
    Form(&'a host::HostPipeline, [u32; 3]),
    /// Not at all: the builder pipeline's form for it is refused.
    Missing(String),
}

/// How a dispatch counted in threads runs with the title pipeline.
#[cfg(windows)]
pub(crate) fn counted<'a>(this: This) -> Counted<'a> {
    let Some(t) = (!this.is_null()).then(|| pipeline(this).threads.as_ref()).flatten() else {
        return Counted::Groups;
    };
    match make::ready(&t.pending) {
        Some(p) => Counted::Form(p, t.group),
        None => Counted::Missing(format!(
            "a DispatchX counted in threads with compute {}, whose form for it is not made",
            pipeline(this).shaders.first().map_or("?", |s| s.hash.as_str())
        )),
    }
}

/// How a dispatch counted in threads (`DispatchX` with flag 0x20) runs on Metal.
#[cfg(windows)]
pub(crate) enum MetalCounted<'a> {
    Groups,
    Form(&'a metal::MetalPipeline, [u32; 3]),
    Missing(String),
}

/// How a dispatch counted in threads runs on Metal with the title pipeline.
#[cfg(windows)]
pub(crate) fn metal_counted<'a>(this: This) -> MetalCounted<'a> {
    let Some(t) = (!this.is_null()).then(|| pipeline(this).threads.as_ref()).flatten() else {
        return MetalCounted::Groups;
    };
    match make::ready_metal(&t.pending) {
        Some(p) => MetalCounted::Form(p, t.group),
        None => MetalCounted::Missing(format!(
            "a DispatchX counted in threads with compute {}, whose Metal form for it is not made",
            pipeline(this).shaders.first().map_or("?", |s| s.hash.as_str())
        )),
    }
}

/// The BVH builder runs no more in this run (`builder::trip`).
#[cfg(windows)]
pub(crate) fn stop_builder(why: String) {
    builder::trip(why);
}

/// The host GPU ended a submission before it finished: under
/// `VICTORY_BVH_BUILDER=1` the builder stops if it ran this frame or the
/// last (`builder::submission_lost`).
#[cfg(windows)]
pub(crate) fn submission_lost() {
    builder::submission_lost();
}

/// Whether the builder's dispatches run in the current frame
/// ([`builder::runs`]): the title's acceleration structures are there to trace.
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    builder::runs()
}

/// Whether a dispatch with the title pipeline is held back: it is the
/// acceleration-structure builder's, which does not run this frame
/// ([`builder::runs`]).
#[cfg(windows)]
pub(crate) fn held_back(this: This) -> bool {
    !this.is_null() && pipeline(this).builder && !builder::runs()
}

/// Whether a dispatch with the title pipeline is left out: it is one of
/// the ray passes `VICTORY_RAY_SKIP` leaves out (`crate::ray_skip`: by
/// default the activation and the shadow rays upstream, none here unless
/// set), and the
/// acceleration-structure builder does not run this frame
/// ([`builder::runs`]), so there is nothing to trace against. Counted
/// there when it is.
///
/// mac: on `VICTORY_AB` side `b` (`crate::ab`), the recording list's: the
/// parts that side leaves out.
#[cfg(windows)]
pub(crate) fn ray_pass_left_out(this: This, b: bool) -> bool {
    if this.is_null() {
        return false;
    }
    let kind = pipeline(this).ray_pass;
    if kind == 0 {
        return false;
    }
    let kind = kind & crate::ray_skip::parts_at(b);
    if kind == 0 || builder::runs() {
        return false;
    }
    crate::ray_skip::left_out(kind);
    true
}

/// [`ray_pass_left_out`], asked ahead and not counted (mac: hoisted clamps
/// of indirect dispatches, `crate::list`).
#[cfg(windows)]
pub(crate) fn ray_pass_is_left_out(this: This, b: bool) -> bool {
    !this.is_null() && {
        let kind = pipeline(this).ray_pass;
        kind != 0 && (kind & crate::ray_skip::parts_at(b)) != 0
    } && !builder::runs()
}

/// What the title pipeline's programs are to the ambient stand-in
/// ([`crate::ambient`]): bits, 0 for nothing.
#[cfg(windows)]
pub(crate) fn ambient_role(this: This) -> u8 {
    if this.is_null() { 0 } else { pipeline(this).ambient }
}

/// mac: whether the title pipeline's program is the one
/// `VICTORY_ALPHA_LIGHT` works after ([`crate::alpha_light`]).
#[cfg(windows)]
pub(crate) fn alpha_light(this: This) -> bool {
    !this.is_null() && pipeline(this).alpha_light
}

/// mac: the title pipeline's shader hashes, as logged
/// (`crate::render_size`).
#[cfg(windows)]
pub(crate) fn shader_hashes<'a>(this: This) -> impl Iterator<Item = &'a str> {
    (!this.is_null())
        .then(|| pipeline(this))
        .into_iter()
        .flat_map(|p: &'a Pipeline| p.shaders.iter().map(|s| s.hash.as_str()))
}

/// A title DLL was mapped at `base`, `size` bytes (the acceleration-
/// structure builder's pipelines are known by its image).
#[cfg(windows)]
pub fn note_title_dll(file: &str, base: usize, size: usize) {
    builder::note_title_dll(file, base, size);
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// mac: [`making`] for victory-hle (`VICTORY_KEYS=menu:`): the frame line's
/// "being made" count, one atomic load.
#[cfg(windows)]
pub fn waiting() -> u64 {
    making()
}

/// mac: a draw or dispatch with title pipeline `this` is left out because
/// its Metal pipeline is not there; counted for the Metal frame line
/// ([`take_left_out`]). Log only.
#[cfg(windows)]
pub(crate) fn note_left_out(this: This) {
    if !this.is_null() {
        make::note_left_out(&pipeline(this).host);
    }
}

/// mac: the draws and dispatches left out since the last call for a
/// pipeline not made yet, and for one refused, not translated or skipped
/// (the Metal frame line's `skipped_unmade` and `skipped_refused`).
#[cfg(windows)]
pub(crate) fn take_left_out() -> [u64; 2] {
    make::take_left_out()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics and by `shader
/// translated` lines.
#[cfg(any(windows, test))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

/// `VICTORY_SKIP_PIPELINES=<hash>,...`: a pipeline with any of these shaders
/// gets no host pipeline, so its draws and dispatches are dropped as those of
/// a shader that does not translate are. Read once; in every build (it was a
/// diagnostics switch), to leave the title's costly passes out of a normal
/// run. Unset, the list is empty and [`skipped_shader`] returns at its first
/// line: once per pipeline the title creates, nothing per draw.
#[cfg(windows)]
fn skip_hashes() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        let hashes = parse_skip_hashes(&value);
        if let Some(line) = skip_line(&value, hashes.len()) {
            tracing::info!("{line}");
        }
        hashes
    })
}

/// The line logged once when `VICTORY_SKIP_PIPELINES` is set to `value` and
/// `hashes` of its entries are shader hashes; none when it is unset or empty.
#[cfg(any(windows, test))]
fn skip_line(value: &str, hashes: usize) -> Option<String> {
    (!value.trim().is_empty()).then(|| {
        format!(
            "VICTORY_SKIP_PIPELINES: pipelines with any of {hashes} shader hashes get no host pipeline; \
             their draws and dispatches are dropped"
        )
    })
}

/// Reads `VICTORY_SKIP_PIPELINES` now (the host device is ready), so that its
/// line is logged at start and not with the title's first pipeline.
#[cfg(windows)]
pub(crate) fn note_skips() {
    let _ = skip_hashes();
}

#[cfg(windows)]
fn skipped_shader<'a>(shaders: &'a [Arc<Shader>], hashes: &[String]) -> Option<&'a str> {
    if hashes.is_empty() {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && pipeline(this).host.skipped_shader.is_some()
}

/// The shaders of `this`, as host pipelines are named (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn shaders_of(this: This) -> String {
    if this.is_null() {
        return "no pipeline".into();
    }
    format!("{:?}", pipeline(this).shaders)
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        p.host
            .skipped_shader
            .as_deref()
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops
        .get_or_insert_with(HashMap::new)
        .entry(why)
        .or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    // SAFETY: the title passes `size` bytes of shader code.
    code_of(code).map(|bytes| shader(stage, unsafe { &*bytes }))
}

/// The bytes a stage's bytecode names, if any.
fn code_of(code: &Bytecode) -> Option<*const [u8]> {
    (!code.code.is_null() && code.size != 0)
        .then(|| std::ptr::slice_from_raw_parts(code.code, code.size))
}

/// `code`: the title's bytecode pointers (by which a pipeline of the
/// acceleration-structure builder is known, [`builder`]).
fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    code: &[*const u8],
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let builder = !code.is_empty() && builder::created_by_builder(code);
    #[cfg(not(windows))]
    let _ = code;
    // Mac (`VICTORY_BVH_BUILDER=1`): a builder compute pipeline runs from
    // forms of its own (`builder::forms`); otherwise from the shared shaders.
    #[cfg(windows)]
    let forms = (builder && graphics.is_none())
        .then(|| builder::forms(&shaders, code))
        .flatten();
    #[cfg(windows)]
    let (host, threads) = match forms {
        Some(f) => (f.plain, Some(f.threads)),
        None => (
            Arc::new(make::Pending::new(shaders.clone(), graphics, skip_hashes())),
            None,
        ),
    };
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    if builder {
        builder::note(&host, threads.is_some());
        if let Some(t) = &threads {
            builder::note_threads(t);
        }
    }
    #[cfg(windows)]
    let ambient = crate::ambient::role(shaders.iter().map(|s| s.hash.as_str()));
    // Never a program the stand-in works after (it would not run).
    #[cfg(windows)]
    let ray_pass = if ambient == 0 {
        crate::ray_skip::kind(shaders.iter().map(|s| s.hash.as_str()))
    } else {
        0
    };
    #[cfg(windows)]
    let alpha_light = crate::alpha_light::follows(shaders.iter().map(|s| s.hash.as_str()));
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        #[cfg(windows)]
        threads,
        #[cfg(windows)]
        ambient,
        #[cfg(windows)]
        ray_pass,
        #[cfg(windows)]
        alpha_light,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        &[],
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        &[desc.stage.code],
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a whole stream.
    let stream = unsafe { std::slice::from_raw_parts(desc.stream, desc.size) };
    #[allow(unused_variables)]
    let (shaders, graphics) = read_stream(stream, copy);
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        &[],
        iid,
        out,
    )
}

#[cfg(windows)]
type Graphics = host::GraphicsState;
#[cfg(not(windows))]
type Graphics = ();

/// A stream's shaders (each made by `shader` from its stage and bytecode)
/// and graphics state. Its pointers (shader code, input elements) must be
/// valid: the title's own, or the pre-build's.
fn read_stream(
    stream: &[u8],
    shader: impl Fn(&'static str, &Bytecode) -> Option<Arc<Shader>>,
) -> (Vec<Arc<Shader>>, Graphics) {
    let mut shaders = Vec::new();
    #[allow(unused_mut, clippy::let_unit_value)]
    let mut graphics = Graphics::default();
    let mut at = 0;
    while at + 8 <= stream.len() {
        let kind = u32::from_le_bytes(stream[at..at + 4].try_into().expect("4 bytes"));
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if at + size > stream.len() {
            break;
        }
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8, which the
            // slice does not promise to be aligned.
            let code = unsafe { stream.as_ptr().add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(shader(stage, &code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, stream.as_ptr().add(at))
        };
        at += size;
    }
    // mac (`VICTORY_NO_DEPTH_WRITE`, off by default): listed pixel shaders'
    // pipelines get no depth write.
    #[cfg(windows)]
    no_depth_write::apply(&shaders, &mut graphics);
    (shaders, graphics)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
mod builder;
#[cfg(windows)]
pub(crate) mod host;
#[cfg(any(windows, test))]
pub(crate) mod layout;
#[cfg(windows)]
pub(crate) mod metal;
#[cfg(windows)]
mod shadow_pairs;
#[cfg(windows)]
mod library;
#[cfg(windows)]
pub use library::lod_history::load as load_lod_history;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) use make::lod_jobs::log as log_lod_history;
// ZverDVD 0.6.5, WinMac #718. Reuse the existing absolute screen deadline.
#[cfg(windows)]
mod once;
#[cfg(windows)]
mod short_first;
// mac: a frame's waiting for pipelines, for all its threads together.
#[cfg(windows)]
mod frame_wait;
#[cfg(windows)]
pub(crate) mod no_depth_write;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod screen;
#[cfg(all(test, windows, feature = "diagnostics"))]
mod placed_uav_tests;

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    if std::env::var_os("VICTORY_SPILL_SHADERS").is_some_and(|v| v != "0") {
        let spill = dir.with_file_name("shader-containers");
        if crate::make_dir(&spill).is_ok() {
            tracing::info!(dir = %spill.display(), "shader containers kept on disk until translated");
            let _ = SPILL_DIR.set(spill);
        }
    }
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
}

/// Additional graphics states seen with a pack record's programs.
/// The prebuilder requires exact early-list membership before making one.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ListedVariant {
    DualSource,
    Depth16,
    MaxDepthOff,
}

/// The pre-build: a title pipeline made ahead of a run into the pipeline
/// library (`use_pipeline_cache`), by the code a run makes it with, so the
/// run finds it there under the same name.
#[cfg(windows)]
pub struct Prebuild {
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Box<host::GraphicsState>>,
}

// SAFETY: as `make::Pending`: the graphics state's input elements point
// into its own names, and it is only read.
#[cfg(windows)]
unsafe impl Send for Prebuild {}

#[cfg(windows)]
impl Prebuild {
    /// The pipeline a creation stream describes, as the title passes it to
    /// the device.
    ///
    /// # Safety
    /// The stream's pointers point at live shader code and input elements.
    pub unsafe fn graphics(stream: &[u8]) -> Prebuild {
        // Shaders of their own: a pre-build must not keep every container.
        let own = |stage, code: &Bytecode| {
            // SAFETY: the caller's pointers.
            code_of(code).map(|b| Arc::new(Shader::new(stage, unsafe { &*b })))
        };
        let (shaders, graphics) = read_stream(stream, own);
        Prebuild {
            shaders,
            graphics: Some(Box::new(graphics)),
        }
    }

    /// The compute pipeline of a container.
    pub fn compute(container: &[u8]) -> Prebuild {
        Prebuild {
            shaders: vec![Arc::new(Shader::new("compute", container))],
            graphics: None,
        }
    }

    /// A second description of the same programs for a listed Metal job.
    /// Never mutate the title pipeline, infer a missing stage or combine edits.
    pub fn listed_alternative(mut self) -> Option<(ListedVariant, Self)> {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let g = self.graphics.as_deref_mut()?;
        if !self.shaders.iter().any(|s| s.stage == "pixel")
            || g.targets.RTFormats[0] == DXGI_FORMAT_UNKNOWN
        {
            return None;
        }
        let b = &mut g.blend;
        let t = b.RenderTarget[0];
        if b.AlphaToCoverageEnable.as_bool() || t.LogicOpEnable.as_bool()
            || t.RenderTargetWriteMask != 15
        {
            return None;
        }
        // One three-target MAX pass also runs with depth testing off.
        // Keep the attachment and both programs. The prebuilder still
        // requires the full alternate key in the early list.
        if g.targets.NumRenderTargets == 3
            && g.targets.RTFormats.iter().map(|f| f.0).eq([41, 61, 61, 0, 0, 0, 0, 0])
            && g.depth_format == DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            && (g.samples.Count, g.samples.Quality) == (1, 0)
            && b.IndependentBlendEnable.as_bool() && t.BlendEnable.as_bool()
            && (t.SrcBlend, t.DestBlend, t.BlendOp) == (D3D12_BLEND_ONE, D3D12_BLEND_ONE, D3D12_BLEND_OP_MAX)
            && (t.SrcBlendAlpha, t.DestBlendAlpha, t.BlendOpAlpha) == (D3D12_BLEND_ONE, D3D12_BLEND_ZERO, D3D12_BLEND_OP_ADD)
            && g.depth.DepthEnable.as_bool() && !g.depth.StencilEnable.as_bool()
            && g.depth.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ZERO
            && g.depth.DepthFunc == D3D12_COMPARISON_FUNC_GREATER_EQUAL
            && self.shaders.iter().map(|s| s.stage).eq(["vertex", "pixel"])
        {
            g.depth.DepthEnable = false.into();
            g.depth.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
            return Some((ListedVariant::MaxDepthOff, self));
        }
        if (t.BlendOp, t.BlendOpAlpha) != (D3D12_BLEND_OP_ADD, D3D12_BLEND_OP_ADD) {
            return None;
        }
        if g.targets.NumRenderTargets == 1
            && !b.IndependentBlendEnable.as_bool() && t.BlendEnable.as_bool()
            && (t.SrcBlend, t.SrcBlendAlpha) == (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_SRC_ALPHA)
            && (t.DestBlend, t.DestBlendAlpha) == (D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA)
            && b.RenderTarget[1..].iter().all(|r| r.RenderTargetWriteMask == 15)
        {
            b.IndependentBlendEnable = true.into();
            let t = &mut b.RenderTarget[0];
            t.SrcBlend = D3D12_BLEND_ONE;
            t.DestBlend = D3D12_BLEND_SRC1_COLOR;
            t.SrcBlendAlpha = D3D12_BLEND_ONE;
            t.DestBlendAlpha = D3D12_BLEND_SRC1_ALPHA;
            for r in &mut b.RenderTarget[1..] {
                r.RenderTargetWriteMask = 0;
            }
            return Some((ListedVariant::DualSource, self));
        }
        if g.targets.NumRenderTargets == 6
            && b.IndependentBlendEnable.as_bool() && !t.BlendEnable.as_bool()
            && (t.SrcBlend, t.SrcBlendAlpha) == (D3D12_BLEND_ONE, D3D12_BLEND_ONE)
            && (t.DestBlend, t.DestBlendAlpha) == (D3D12_BLEND_ZERO, D3D12_BLEND_ZERO)
            && g.depth_format == DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            && g.targets.RTFormats[1..].iter().map(|f| f.0).eq([28, 28, 28, 34, 28, 0, 0])
        {
            g.depth_format = DXGI_FORMAT_D16_UNORM;
            // The input may have been console D16_S8 mapped to D32_S8.
            // A real D16_UNORM creation has no scaled stencil-depth bias.
            g.title_d16_s8 = false;
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[1..6].fill(DXGI_FORMAT_UNKNOWN);
            return Some((ListedVariant::Depth16, self));
        }
        None
    }

    /// What a run lists the pipeline by (its early list).
    pub fn key(&self) -> String {
        make::key(&self.shaders, self.graphics.as_deref())
    }

    /// Its shaders and state as a diagnostics build logs them.
    pub fn describe(&self) -> String {
        let state = self.graphics.as_ref().map(|g| g.describe()).unwrap_or_default();
        format!("{:?}\t{state}", self.shaders)
    }

    /// Makes the host pipeline, or finds it in the library; why not if it
    /// gets none. On Metal: the Metal pipelines a run makes of it, for the
    /// bridge's cache ([`make::prebuild_metal`]).
    pub fn make(self) -> Result<(), String> {
        // Without the run's log lines per shader and pipeline: tens of
        // thousands of them would bury the pre-build's own report.
        let quiet = tracing::Dispatch::none();
        if crate::metal::on() {
            let shaders = self.shaders.clone();
            let made = tracing::dispatcher::with_default(&quiet, || {
                make::prebuild_metal(self.shaders, self.graphics)
            });
            return if made { Ok(()) } else { Err(no_pipeline(&shaders)) };
        }
        let key = self.key();
        library::keep_early_list();
        let made = tracing::dispatcher::with_default(&quiet, || {
            host::HostPipeline::new(&self.shaders, self.graphics.as_deref())
        });
        #[cfg(feature = "diagnostics")]
        make::log_built(&key);
        if made.is_some() {
            // shortcut: a pipeline the library refused to store is listed
            // too; a run then makes it at first use.
            library::note_prebuilt(key);
        }
        library::save(false);
        match made {
            Some(_) => Ok(()),
            None => Err(no_pipeline(&self.shaders)),
        }
    }
}

/// Why the pre-build got no pipeline of `shaders`.
#[cfg(windows)]
fn no_pipeline(shaders: &[Arc<Shader>]) -> String {
    match shaders.iter().find(|s| s.translated().is_none()) {
        Some(s) => format!("{} shader does not translate", s.stage),
        None => "the host refuses it".into(),
    }
}

/// Whether pipelines are Metal's (`VICTORY_GPU=metal`).
#[cfg(windows)]
pub fn on_metal() -> bool {
    crate::metal::on()
}

/// Whether Metal pipelines can be made: the bridge loads and has a device.
#[cfg(windows)]
pub fn metal_ready() -> bool {
    crate::metal::metal().is_some()
}

/// Host pipelines made, and loaded from the library, since the start.
#[cfg(windows)]
pub fn pipeline_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (library::MADE.load(Relaxed), library::LOADED.load(Relaxed))
}

/// Whether a pre-build has put the title pipeline `key` in the library
/// (a second pre-build skips it without translating or loading anything).
#[cfg(windows)]
pub fn prebuilt(key: &str) -> bool {
    library::prebuilt(key)
}

/// The place of the title pipeline `key` in the list of those earlier runs
/// drew or dispatched with, the ones to make first ahead; none if not on it.
#[cfg(windows)]
pub fn early_place(key: &str) -> Option<usize> {
    library::early_place(key)
}

#[cfg(test)]
mod tests {

    #[test]
    fn lean_pull_channels_and_packing_are_requested_separately() {
        assert_eq!(super::pull_lean_of(""), (false, false, vec![]));
        assert_eq!(super::pull_lean_of(" reads, f16 "), (true, true, vec![]));
        assert_eq!(super::pull_lean_of("f16, other"), (false, true, vec!["other"]));
    }
    /// `VICTORY_METAL_CONSERVATIVE_GRID`: 1, or a grid's size in cells.
    #[test]
    fn a_grid_is_on_or_has_a_size() {
        assert_eq!(super::grid_size(" 1 "), Some(victory_shader::emit::SMALLEST_GRID));
        assert_eq!(super::grid_size("40x23"), Some([40, 23]));
        for off in ["", "0", "2", "40", "40x", "x23", "40x23x1", "0x0", "40x-3", "3x40", "40x5000"] {
            assert_eq!(super::grid_size(off), None, "{off}");
        }
    }

    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    /// Unset or empty, `VICTORY_SKIP_PIPELINES` gives no hashes and no line;
    /// set, one line with the count of hashes taken (0 if none was one).
    #[test]
    fn skip_line_only_when_set() {
        assert!(super::parse_skip_hashes("").is_empty());
        assert_eq!(super::skip_line("", 0), None);
        assert_eq!(super::skip_line("  ", 0), None);
        let value = "0123456789abcdef,0011223344556677,xyz";
        let hashes = super::parse_skip_hashes(value);
        let line = super::skip_line(value, hashes.len()).expect("a line when set");
        assert!(line.starts_with("VICTORY_SKIP_PIPELINES: ") && line.contains(" 2 shader hashes "), "{line}");
        let none = super::skip_line("xyz", 0).expect("a line when set");
        assert!(none.contains(" 0 shader hashes "), "{none}");
    }

    use super::*;
    use crate::object::{S_OK, slot};

    #[test]
    fn variants_share_the_first_translation_and_retry_a_panic() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let start = Barrier::new(8);
        let slots = VariantSlots::default();
        let hits = std::thread::scope(|scope| {
            let workers = (0..8).map(|_| scope.spawn(|| {
                start.wait();
                variant(&slots, (1, false), || {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(Some(Arc::new(7)))
                }).unwrap()
            })).collect::<Vec<_>>();
            workers.into_iter().map(|w| w.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(hits.iter().all(|hit| Arc::ptr_eq(hit, &hits[0])));
        assert!(variant(&slots, (1, true), || {
            assert!(slots.try_lock().is_ok(), "other keys need the map during a translation");
            Ok(None)
        }).is_none());
        assert!(variant(&slots, (1, true), || panic!("cached refusal")).is_none());
        let panic = std::panic::catch_unwind(|| variant(&slots, (2, false), || panic!("interrupted")));
        assert!(panic.is_err());
        assert_eq!(variant(&slots, (2, false), || Ok(Some(Arc::new(9)))).as_deref(), Some(&9));
        assert!(variant(&slots, (3, false), || Err(MissingSource)).is_none());
        assert_eq!(variant(&slots, (3, false), || Ok(Some(Arc::new(11)))).as_deref(), Some(&11));
    }

    #[test]
    fn linked_lod_and_ordinary_draws_keep_distinct_translations() {
        use victory_shader::emit::Options;

        let shaders = ([1; 32], Some([2; 32]));
        let runtime = Options {
            early_depth: true,
            ..Options::default()
        };
        let masked = Options {
            lod_mask: true,
            ..Options::default()
        };
        let base = LinkedVariant::new(shaders, None);
        let lod = LinkedVariant::new(shaders, Some(&masked));
        assert_eq!(base, LinkedVariant::new(shaders, Some(&runtime)));
        assert_eq!(base.options(runtime), runtime);
        let depth = LinkedVariant::new(([1; 32], None), None);
        assert_ne!(base, depth);
        assert_eq!(depth, LinkedVariant::new(([1; 32], None), Some(&masked)));
        assert_eq!(depth.options(runtime), runtime);
        assert_eq!(lod.options(runtime), Options { lod_mask: true, ..runtime });

        // The normal pipeline is ready first. Its cached pair must not
        // replace the masked pixel stage, even if the latter fails to link.
        let mut linked = HashMap::from([(base, Some(base.options(runtime)))]);
        assert!(!linked.contains_key(&lod));
        linked.insert(lod, None);
        assert_eq!(linked[&base], Some(runtime));
        linked.insert(lod, Some(lod.options(runtime)));
        assert_eq!(linked.len(), 2);
        assert!(linked[&lod].unwrap().lod_mask);
        assert!(!linked[&base].unwrap().lod_mask);
    }

    /// The slice a title's stream (or a pre-build's) is in need not be
    /// 8-aligned: its bytecode is read as it lies.
    #[test]
    fn a_stream_of_any_alignment_is_read() {
        let mut backing = [0u64; 5];
        // SAFETY: the 40 bytes of `backing`, one off its (aligned) start.
        let stream = unsafe { std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>().add(1), 32) };
        stream[..4].copy_from_slice(&1u32.to_le_bytes()); // vertex shader
        stream[8..16].copy_from_slice(&0x1000usize.to_le_bytes());
        stream[16..24].copy_from_slice(&7usize.to_le_bytes());
        assert_ne!(stream.as_ptr() as usize % 8, 0);
        let seen = std::cell::RefCell::new(Vec::new());
        read_stream(stream, |stage, code| {
            seen.borrow_mut().push((stage, code.code as usize, code.size));
            None
        });
        assert_eq!(*seen.borrow(), [("vertex", 0x1000, 7)]);
    }

    /// A spilled container leaves memory, is on disk whole, and one already
    /// there is kept rather than written again.
    #[cfg(windows)]
    #[test]
    fn spilled_containers_round_trip_through_their_file() {
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 31) as u8).collect();
        let full = *blake3::hash(&bytes).as_bytes();
        let s = Shader::new("pixel", &bytes);
        spill_to(dir.path(), &s, &full);
        assert!(s.container.lock().unwrap().is_empty(), "left memory");
        assert_eq!(s.spilled.get(), Some(&full));
        assert_eq!(crate::read_file(&spill_path(dir.path(), &full)).unwrap(), bytes);
        let again = Shader::new("pixel", &bytes);
        spill_to(dir.path(), &again, &full);
        assert!(again.container.lock().unwrap().is_empty() && again.spilled.get() == Some(&full));
    }

    #[cfg(windows)]
    #[test]
    fn spilled_containers_never_publish_or_accept_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = [9u8; 32];
        let full = *blake3::hash(&bytes).as_bytes();
        let path = spill_path(dir.path(), &full);
        let consumed = Shader::new("compute", &bytes);
        consumed.container.lock().unwrap().clear();
        spill_to(dir.path(), &consumed, &full);
        assert!(consumed.spilled.get().is_none() && !path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, []).unwrap();
        let next = Shader::new("compute", &bytes);
        spill_to(dir.path(), &next, &full);
        // A host may refuse replacement. Keep the source in that case.
        if next.spilled.get().is_some() {
            assert_eq!(crate::read_file(&path).unwrap(), bytes);
        } else {
            assert_eq!(next.container.lock().unwrap().as_slice(), &bytes);
        }
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.lock().unwrap().clone()))
            .collect()
    }

    /// A compute pipeline the acceleration-structure builder creates (its
    /// bytecode in the builder's image) is known as the builder's, and its
    /// dispatches are held back while its host pipeline is not made: here
    /// never, as its bytes are no shader container. Pipelines of other
    /// code are never held back.
    #[cfg(windows)]
    #[test]
    fn builder_dispatches_wait_for_every_builder_pipeline() {
        let _one = builder::test_lock();
        // Only an enabled builder starts its pipelines eagerly. Use the
        // same scoped setting as the thread-counted dispatch test.
        let _on = builder::ForcedOn::new();
        let code = [0xB0u8; 64];
        let create = |code: &[u8]| {
            let desc = ComputeHead {
                root: std::ptr::null(),
                stage: Bytecode {
                    code: code.as_ptr(),
                    size: code.len(),
                },
            };
            let mut p: This = std::ptr::null();
            assert_eq!(
                create_compute(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
                S_OK
            );
            p
        };
        builder::note_title_dll("xboxbvhbuilder.DLL", code.as_ptr() as usize, code.len());
        let p = create(&code);
        let other_code = [0xC0u8; 64];
        let other = create(&other_code);
        builder::note_title_dll("XboxBvhBuilder.dll", 0, 0);
        assert!(
            pipeline(p).builder,
            "its bytecode is in the builder's image"
        );
        assert!(!pipeline(other).builder);
        // Its host pipeline is started at once and refused.
        let refused = (0..500).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            make::state(&pipeline(p).host).is_some()
        });
        assert!(refused, "the builder's pipeline was started");
        assert_eq!(make::state(&pipeline(p).host), Some(false));
        assert!(
            held_back(p),
            "one builder pipeline missing: the builder waits"
        );
        assert!(!held_back(other));
        for q in [p, other] {
            slot::<extern "system" fn(This) -> u32>(q, 0x10)(q);
        }
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    #[cfg(windows)]
    #[test]
    fn translation_lets_the_container_go() {
        // Not a container: it does not translate, and goes all the same.
        let s = Shader::new("compute", &[1, 2, 3]);
        assert!(s.translated().is_none());
        assert!(s.container.lock().unwrap().is_empty());
        assert_eq!(s.size, 3);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn listed_max_depth_off_changes_only_the_observed_depth_fields() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let pack = || {
            let mut g = host::GraphicsState::default();
            g.targets.NumRenderTargets = 3;
            g.targets.RTFormats[..3].copy_from_slice(&[41, 61, 61].map(DXGI_FORMAT));
            g.depth_format = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
            g.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
            g.rasterizer.DepthBias = 13;
            g.blend.IndependentBlendEnable = true.into();
            let t = &mut g.blend.RenderTarget[0];
            t.BlendEnable = true.into();
            t.DestBlend = D3D12_BLEND_ONE;
            t.BlendOp = D3D12_BLEND_OP_MAX;
            Prebuild {
                shaders: vec![Arc::new(Shader::new("vertex", b"v")), Arc::new(Shader::new("pixel", b"p"))],
                graphics: Some(Box::new(g)),
            }
        };
        let mut expected = pack();
        let d = &mut expected.graphics.as_mut().unwrap().depth;
        d.DepthEnable = false.into();
        d.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
        let (kind, off) = pack().listed_alternative().unwrap();
        assert_eq!(kind, ListedVariant::MaxDepthOff);
        assert_ne!(off.key(), pack().key());
        assert_eq!(off.describe(), expected.describe());
        assert_eq!(off.key(), expected.key());
        assert!(off.listed_alternative().is_none());

        let reject = |change: fn(&mut host::GraphicsState)| {
            let mut p = pack();
            change(p.graphics.as_deref_mut().unwrap());
            assert!(p.listed_alternative().is_none());
        };
        reject(|g| g.targets.NumRenderTargets = 2);
        reject(|g| g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM);
        reject(|g| g.targets.RTFormats[1] = DXGI_FORMAT_R32_FLOAT);
        reject(|g| g.depth_format = DXGI_FORMAT_D16_UNORM);
        reject(|g| g.samples.Count = 2);
        reject(|g| g.samples.Quality = 1);
        reject(|g| g.depth.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS);
        reject(|g| g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL);
        reject(|g| g.depth.StencilEnable = true.into());
        reject(|g| g.blend.IndependentBlendEnable = false.into());
        reject(|g| g.blend.RenderTarget[0].BlendOp = D3D12_BLEND_OP_ADD);
        reject(|g| g.blend.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_ONE);
        reject(|g| g.blend.RenderTarget[0].RenderTargetWriteMask = 7);
        let mut mesh = pack();
        mesh.shaders[0] = Arc::new(Shader::new("mesh", b"m"));
        assert!(mesh.listed_alternative().is_none());
        let mut no_pixel = pack();
        no_pixel.shaders.truncate(1);
        assert!(no_pixel.listed_alternative().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn listed_alternatives_preserve_other_state_and_programs() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let pack = || {
            let mut g = host::GraphicsState::default();
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            g.depth_format = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            g.rasterizer.DepthBias = 13;
            let t = &mut g.blend.RenderTarget[0];
            t.BlendEnable = true.into();
            t.SrcBlend = D3D12_BLEND_SRC_ALPHA;
            t.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
            t.SrcBlendAlpha = D3D12_BLEND_SRC_ALPHA;
            t.DestBlendAlpha = D3D12_BLEND_INV_SRC_ALPHA;
            Prebuild {
                shaders: vec![Arc::new(Shader::new("mesh", b"m")), Arc::new(Shader::new("pixel", b"p"))],
                graphics: Some(Box::new(g)),
            }
        };
        let mut expected = pack();
        let b = &mut expected.graphics.as_mut().unwrap().blend;
        b.IndependentBlendEnable = true.into();
        let t = &mut b.RenderTarget[0];
        (t.SrcBlend, t.DestBlend) = (D3D12_BLEND(2), D3D12_BLEND(16));
        (t.SrcBlendAlpha, t.DestBlendAlpha) = (D3D12_BLEND(2), D3D12_BLEND(18));
        for r in &mut b.RenderTarget[1..] { r.RenderTargetWriteMask = 0; }
        let (kind, dual) = pack().listed_alternative().unwrap();
        assert_eq!(kind, ListedVariant::DualSource);
        assert_ne!(dual.key(), pack().key());
        assert_eq!(dual.describe(), expected.describe());
        assert_eq!(dual.key(), expected.key());
        assert!(dual.listed_alternative().is_none());
        let mut no_ps = pack();
        no_ps.shaders.truncate(1);
        assert!(no_ps.listed_alternative().is_none());
        let mut masked = pack();
        masked.graphics.as_mut().unwrap().blend.RenderTarget[7].RenderTargetWriteMask = 0;
        assert!(masked.listed_alternative().is_none());
        let no_blend = || {
            let mut m = pack();
            let g = m.graphics.as_mut().unwrap();
            g.blend = host::GraphicsState::default().blend;
            g.blend.IndependentBlendEnable = true.into();
            m
        };
        let multi = || {
            let mut m = no_blend();
            let t = &mut m.graphics.as_mut().unwrap().targets;
            t.NumRenderTargets = 6;
            t.RTFormats[1..6].copy_from_slice(&[28, 28, 28, 34, 28].map(DXGI_FORMAT));
            m
        };
        assert!(no_blend().listed_alternative().is_none());
        let mut other = multi();
        other.graphics.as_mut().unwrap().targets.RTFormats[4] = DXGI_FORMAT(28);
        assert!(other.listed_alternative().is_none());
        let (kind, one) = multi().listed_alternative().unwrap();
        assert_eq!(kind, ListedVariant::Depth16);
        let mut expected = no_blend();
        expected.graphics.as_mut().unwrap().depth_format = DXGI_FORMAT(55);
        assert_eq!(one.describe(), expected.describe());
        assert_eq!(one.key(), expected.key());

        // D16_S8 also arrives as D32_S8, but carries a bias scaling flag.
        // Its D16-only variant must match a direct D16_UNORM creation.
        let mut from_stencil = multi();
        from_stencil.graphics.as_mut().unwrap().title_d16_s8 = true;
        let (kind, pure_depth) = from_stencil.listed_alternative().unwrap();
        assert_eq!(kind, ListedVariant::Depth16);
        assert!(!pure_depth.graphics.as_ref().unwrap().title_d16_s8);
        assert_eq!(pure_depth.key(), expected.key());
    }

    /// The pre-build reads a stream as the title's creation does: the same
    /// shaders and state, so the same key and the same host pipeline name.
    #[cfg(windows)]
    #[test]
    fn a_prebuild_is_the_pipeline_the_title_creates() {
        let (vs, ps) = ([7u8; 9], [5u8; 6]);
        let name = c"TEXCOORD";
        // One input element: name, index 2, format 16, slot 1, offset 8.
        let mut element = [0u8; 32];
        element[..8].copy_from_slice(&(name.as_ptr() as u64).to_le_bytes());
        for (i, w) in [2u32, 16, 1, 8, 0, 0].iter().enumerate() {
            element[8 + 4 * i..12 + 4 * i].copy_from_slice(&w.to_le_bytes());
        }
        let mut stream = vec![0u8; 0x2b0];
        let put = |s: &mut Vec<u8>, at: usize, v: u64| {
            s[at..at + 8].copy_from_slice(&v.to_le_bytes())
        };
        let kinds = [(0x10, 1), (0x28, 2), (0x40, 3), (0x58, 4), (0x70, 5), (0x88, 8)];
        for (at, kind) in kinds.into_iter().chain([(0x210, 21), (0x250, 17)]) {
            put(&mut stream, at, kind);
        }
        put(&mut stream, 0x18, vs.as_ptr() as u64);
        put(&mut stream, 0x20, vs.len() as u64);
        put(&mut stream, 0x30, ps.as_ptr() as u64);
        put(&mut stream, 0x38, ps.len() as u64);
        put(&mut stream, 0x8c, 1 << 32); // independent blend
        put(&mut stream, 0x1d8, 9 | 0xffff_ffff << 32);
        put(&mut stream, 0x1e0, 10 | 3 << 32); // solid fill
        put(&mut stream, 0x254, 1);
        put(&mut stream, 0x260, 12);
        put(&mut stream, 0x268, element.as_ptr() as u64);
        put(&mut stream, 0x270, 1);
        put(&mut stream, 0x278, 14 | 4 << 32);
        put(&mut stream, 0x280, 15 | 87 << 32);
        put(&mut stream, 0x2a0, 1 << 32);
        put(&mut stream, 0x2a8, 16 | 40 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        assert_eq!(create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p), S_OK);
        // SAFETY: the stream points at live code and elements.
        let pre = unsafe { Prebuild::graphics(&stream) };
        let title = pipeline(p);
        assert_eq!(pre.key(), title.host.key);
        let state = title.host.graphics.as_deref().unwrap().describe();
        assert!(state.contains(r#"\"TEXCOORD\" 2 16 1 8 0 0"#), "{state}");
        assert_eq!(pre.describe(), format!("{:?}\t{state}", title.shaders));
        // Another state is another pipeline.
        put(&mut stream, 0x1e0, 10 | 2 << 32);
        // SAFETY: as above.
        assert_ne!(unsafe { Prebuild::graphics(&stream) }.key(), title.host.key);
    }
}

#[cfg(all(test, windows))]
mod depth_bounds_test;
#[cfg(all(test, windows))]
mod mask_tests;
#[cfg(all(test, windows))]
pub(crate) mod thread_dispatch_tests;

#[cfg(all(test, windows))]
mod format_tests {
    /// Buffer accesses with a format mark the code; plain dword loads and
    /// image reads do not.
    #[test]
    fn format_accesses_are_found_in_console_code() {
        let code = |words: &[u32]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let end = 0xBF81_0000;
        // buffer_load_format_x v4, v0, s[8:11], 0 idxen
        assert!(super::reads_formats(&code(&[0xE000_2000, 0x8002_0400, end])));
        // buffer_load_dword v4, v0, s[8:11], 0 idxen
        assert!(!super::reads_formats(&code(&[0xE030_2000, 0x8002_0400, end])));
        assert!(!super::reads_formats(&code(&[end])));
    }
}
