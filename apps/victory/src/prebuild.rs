//! The pipeline pre-build, the warm-up's second half: every pipeline of the
//! title's shader pack made ahead of a run into the host pipeline library
//! the run reads (`<cache>/pipelines`), so that a first run, and a first
//! visit to any place, compiles nothing the pack lists.
//!
//! Each pack record becomes the creation stream the engine would hand the
//! device for that pipeline (`victory_game::pipelines`), which goes through
//! the run's own code (`victory_gpu::pipeline::Prebuild`): a pipeline is
//! only ever used if its host description is the run's, byte for byte.
//! Records whose states cannot be named, or whose shaders are refused, are
//! counted by cause and skipped. The library is saved as it grows: an
//! interrupted pre-build keeps its work, and the next one finds those
//! pipelines there.
//!
//! On Metal (`VICTORY_GPU=metal`) the same records become the Metal pipelines
//! a run makes of them, and what the bridge keeps of those on disk
//! (`VICTORY_METAL_CACHE`) is what the run finds. A launcher asks for the
//! pipelines on the list of earlier runs alone (`--listed`): Metal's compiler
//! takes up to seconds for one, and a first run that waited for them while it
//! played stood still for 15 s at a time.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::Result;
use victory_game::pipelines::{self, Named, Unnamed};
use victory_game::{sgd5, shaderpack};
use victory_gpu::pipeline::{self, ListedVariant, Prebuild};
use victory_shader::{Container, FourCC, HwStage, native_programs};

use crate::shader::{MAX_FILE, Source, sources};
use crate::translate::lock;

/// Where a native program's container is: file, source, and its stage.
type Found = (usize, usize, HwStage);
type Candidate = (Found, Option<u64>);

/// A native program can occur in more than one container. Prefer the
/// pack's explicit SGD5 shader identity when it names the stage. Break
/// ties by file and source order, independent of the unpacking workers.
fn source_for(candidates: &[Candidate], owner: Option<u64>) -> Option<Found> {
    candidates.iter().copied()
        .min_by_key(|&(found, shader)| (owner.is_some() && shader != owner, found))
        .map(|(found, _)| found)
}

/// The index admits only parsed containers with supported native programs.
/// Keep exactly the bytes the title passes, excluding any following records.
/// Raw files live throughout preparation. Reuse a packed record's allocation
/// until Prebuild takes its own copy of the shader.
fn container_bytes(bytes: Cow<'_, [u8]>) -> Option<Cow<'_, [u8]>> {
    if !bytes.starts_with(b"DXBC") {
        return None;
    }
    let size = u32::from_le_bytes(bytes.get(0x18..0x1c)?.try_into().ok()?) as usize;
    if !(0x20..=bytes.len()).contains(&size) {
        return None;
    }
    Some(match bytes {
        Cow::Borrowed(data) => Cow::Borrowed(&data[..size]),
        Cow::Owned(mut data) => {
            data.truncate(size);
            Cow::Owned(data)
        }
    })
}

/// One pipeline to make: a graphics or compute record of the pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Job {
    Graphics(usize),
    Compute(usize),
}

type Scheduled = (usize, Option<ListedVariant>, Job);

fn order(todo: &mut Vec<Scheduled>, r7: bool) {
    if r7 {
        // Listed ranks are unique per key. Prefer an ordinary pack record
        // over an alternate at that rank, then use pack order for ties.
        todo.sort_unstable();
    } else {
        todo.sort_by_key(|&(rank, _, _)| rank);
    }
    todo.dedup_by(|a, b| a.0 == b.0 && a.0 != usize::MAX);
}

/// `listed`: only the pipelines earlier runs drew with, in their list's order.
pub fn run(paths: &[PathBuf], threads: usize, listed_only: bool) -> Result<()> {
    let started = Instant::now();
    pipeline::use_pipeline_cache(victory_core::Config::load()?.cache_subdir("pipelines")?);
    // Diagnostics, `VICTORY_PREBUILD_KEYS=<file>`: see below. It makes nothing.
    let keys_only = std::env::var_os("VICTORY_PREBUILD_KEYS");
    let metal = pipeline::on_metal();
    let require_list = metal && listed_only && keys_only.is_none();
    if metal && keys_only.is_none() && !pipeline::metal_ready() {
        anyhow::bail!("no Metal device through the bridge: no pipeline can be made ahead");
    }
    // The files that hold shaders (or the pack itself).
    let files: Vec<(PathBuf, Vec<u8>)> = paths
        .iter()
        .flat_map(|root| {
            walkdir::WalkDir::new(root)
                .sort_by_file_name()
                .into_iter()
                .filter_map(Result::ok)
        })
        .filter(|e| e.file_type().is_file() && e.metadata().is_ok_and(|m| m.len() <= MAX_FILE))
        .filter_map(|e| Some((e.path().to_owned(), std::fs::read(e.path()).ok()?)))
        .filter(|(_, d)| d.starts_with(shaderpack::MAGIC) || !sources(d).is_empty())
        .collect();
    // It ships beside the shader databases.
    let found = (files.iter())
        .filter(|(_, d)| d.starts_with(shaderpack::MAGIC) || sgd5::is_sgd5(d))
        .find_map(|(p, d)| Some((p, shaderpack::find(d)?)));
    let Some((pack_path, pack)) = found else {
        if require_list {
            anyhow::bail!("cannot prepare the listed Metal pipelines without the shader pack");
        }
        println!("pipelines    no shader pack among the files: nothing to pre-build");
        return Ok(());
    };
    let pack = shaderpack::Pack::parse(&pack).map_err(anyhow::Error::msg)?;
    let graphics: Vec<shaderpack::Graphics> = pack.graphics().collect();
    let compute: Vec<shaderpack::Compute> = pack.compute().collect();

    // Every container by the hash instructions its native program starts
    // with, which the pack's programs start with too.
    let sources: Vec<Vec<Source>> = files.iter().map(|(_, d)| sources(d)).collect();
    let programs: Mutex<HashMap<[u8; 24], Vec<Candidate>>> = Mutex::new(HashMap::new());
    let mut databases = Vec::new();
    for (f, list) in sources.iter().enumerate() {
        let dbs = sgd5::databases(&files[f].1);
        let by_offset: HashMap<_, _> = dbs.iter()
            .flat_map(|db| db.shaders.iter().flatten())
            .map(|s| (s.record.offset, s.hash))
            .collect();
        databases.extend(dbs);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(list.len()) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(source) = list.get(i) else { break };
                        let Some(bytes) = source.bytes() else {
                            continue;
                        };
                        let owner = match source {
                            Source::Packed(record) => by_offset.get(&record.offset).copied(),
                            Source::Raw { .. } => None,
                        };
                        for (id, stage) in program_ids(&bytes) {
                            lock(&programs).entry(id).or_default().push(((f, i, stage), owner));
                        }
                    }
                });
            }
        });
    }
    let programs = programs.into_inner().unwrap_or_else(|e| e.into_inner());
    let named = Named::find(&pack, &databases);
    eprintln!(
        "{}: shader pack, {} graphics and {} compute pipelines; states named: {} depth-stencil, {} rasteriser, {} blend",
        pack_path.display(),
        graphics.len(),
        compute.len(),
        named.depth.len(),
        named.raster.len(),
        named.blend.len(),
    );

    let container = |code: &[u8], owner: Option<u64>| {
        let (f, i, stage) = source_for(programs.get(&shaderpack::program_id(code)?)?, owner)?;
        let bytes = sources.get(f)?.get(i)?.bytes()?;
        Some((container_bytes(bytes)?, stage))
    };
    // A job's pipeline, or why it has none.
    let prepare = |job: Job| -> Result<Prebuild, String> {
        let g = match job {
            Job::Graphics(i) => &graphics[i],
            Job::Compute(i) => {
                let (cs, _) = container(compute[i].stage.program, Some(compute[i].shader_hash))
                    .ok_or("shader not found")?;
                return Ok(Prebuild::compute(&cs));
            }
        };
        let [ps, vs, gs, ..] = g.stages;
        if g.stages[3..].iter().any(Option::is_some) {
            return Err("stages other than vertex, mesh and pixel".into());
        }
        let (first, stage) = vs
            .or(gs)
            .and_then(|s| container(s.program, Some(g.shader_hash)))
            .ok_or("shader not found")?;
        let pixel = match ps {
            Some(ps) => Some(container(ps.program, None).ok_or("shader not found")?.0),
            None => None,
        };
        let mesh = match stage {
            HwStage::Ms => true,
            HwStage::Vs => false,
            _ => return Err("first stage not a vertex or mesh shader".into()),
        };
        let stream = pipelines::stream(g, &named, &first, mesh, pixel.as_deref()).map_err(|u| {
            match u {
                Unnamed::DepthStencil => "depth-stencil state not named",
                Unnamed::Rasterizer => "rasteriser state not named",
                Unnamed::Blend => "blend state not named",
                Unnamed::Metadata => "metadata not read",
            }
            .to_owned()
        })?;
        // SAFETY: the stream points at `first`, `pixel` and its own input
        // elements, all alive here.
        Ok(unsafe { Prebuild::graphics(stream.bytes()) })
    };

    // A job's shaders as a run names them (diagnostics).
    let shaders_of = |job: Job| {
        let stages: Vec<(&str, &[u8])> = match job {
            Job::Compute(i) => vec![("compute", compute[i].stage.program)],
            Job::Graphics(i) => {
                let [ps, vs, gs, ..] = graphics[i].stages;
                let first = vs
                    .map(|s| ("vertex", s.program))
                    .or(gs.map(|s| ("mesh", s.program)));
                first
                    .into_iter()
                    .chain(ps.map(|s| ("pixel", s.program)))
                    .collect()
            }
        };
        let owner = match job {
            Job::Compute(i) => compute[i].shader_hash,
            Job::Graphics(i) => graphics[i].shader_hash,
        };
        let names: Vec<String> = (stages.iter())
            .map(|(stage, code)| match container(code, (*stage != "pixel").then_some(owner)) {
                Some((c, _)) => format!("{stage} {}", &blake3::hash(&c).to_hex()[..16]),
                None => format!("{stage} ?"),
            })
            .collect();
        format!("[{}]", names.join(", "))
    };
    let mut jobs: Vec<Job> = (0..compute.len()).map(Job::Compute).collect();
    jobs.extend((0..graphics.len()).map(Job::Graphics));
    // Diagnostics, `VICTORY_PREBUILD_KEYS=<file>`: make nothing, list each
    // record's key (what a run lists pipelines by) with its shaders and
    // state as a run's `VICTORY_PIPELINE_LOG` has them, or why it is
    // skipped; and the records each source named states for.
    if keys_only.is_some() {
        let mut by: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for g in &graphics {
            for (kind, h) in [
                ("depth-stencil", g.depth_stencil_hash),
                ("rasteriser", g.rasterizer_hash),
                ("blend", g.blend_hash),
            ] {
                *by.entry((kind, named.source.get(&h).copied().unwrap_or("not named")))
                    .or_default() += 1;
            }
        }
        for ((kind, source), n) in by {
            println!("  {kind:<14} {source:<12} {n:>6} records");
        }
    }
    let skipped: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
    let skip = |why: String| *lock(&skipped).entry(why).or_default() += 1;
    // First every record's key, which needs no translation: what a
    // pre-build put in the library is skipped, what an earlier run drew
    // with is made first, in the order of its list.
    let lines: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let todo: Mutex<Vec<Scheduled>> = Mutex::new(Vec::new());
    let (listed, left) = (AtomicUsize::new(0), AtomicUsize::new(0));
    // An older R7 launcher seeds a shorter list. Preserve its order and
    // all learned entries, filling only missing keys from this runtime.
    let r7 = metal && (listed_only || keys_only.is_some())
        && std::env::var("VICTORY_METAL_PREPARE_R7").as_deref() == Ok("1");
    let supplement = if r7 {
        r7_supplement()
    } else {
        HashMap::new()
    };
    let place = |p: &Prebuild| listed_place(&p.key(), &supplement, pipeline::early_place);
    // The original is always considered independently, including when it
    // already matched. No translation or driver work for an unlisted key.
    let alternate = |p: Prebuild| {
        if !r7 { return None; }
        let (kind, other) = p.listed_alternative()?;
        Some((place(&other)?, kind, other))
    };
    each(&jobs, threads, |job| match prepare(job) {
        Ok(p) if keys_only.is_some() => {
            lock(&lines).push(format!("{}\t{job:?}\t{}", p.key(), p.describe()));
            if let Some((_, _, other)) = alternate(p) {
                lock(&lines).push(format!("{}\t{job:?}\t{}", other.key(), other.describe()));
            }
        }
        // Only Direct3D has a pipeline library. A matching entry there
        // would say nothing about a Metal archive.
        Ok(p) if !metal && pipeline::prebuilt(&p.key()) => drop(listed.fetch_add(1, Ordering::Relaxed)),
        Ok(p) => {
            let ordinary = place(&p);
            let extra = alternate(p);
            if ordinary.is_some() || !listed_only {
                lock(&todo).push((ordinary.unwrap_or(usize::MAX), None, job));
            } else if extra.is_none() {
                left.fetch_add(1, Ordering::Relaxed);
            }
            if let Some((rank, kind, _)) = extra {
                lock(&todo).push((rank, Some(kind), job));
            }
        }
        Err(why) => {
            if keys_only.is_some() {
                lock(&lines).push(format!("-\t{job:?}\t{}\t{why}", shaders_of(job)));
            }
            skip(why);
        }
    });
    let listed = listed.into_inner();
    if let Some(file) = keys_only {
        let mut rows = lock(&lines);
        rows.sort_unstable();
        std::fs::write(file, rows.join("\n"))?;
    }
    let mut todo = todo.into_inner().unwrap_or_else(|e| e.into_inner());
    if require_list && !supplement.is_empty() && !todo.iter().any(|&(rank, kind, _)| kind.is_none() && rank < SUPPLEMENT) {
        anyhow::bail!("no listed Metal pipelines matched the shader pack");
    }
    order(&mut todo, r7);
    let materialize = |(rank, variant, job): Scheduled| {
        let p = prepare(job)?;
        let Some(variant) = variant else { return Ok(p) };
        // Recheck the full key's list rank on the actual build pass.
        alternate(p)
            .filter(|&(r, kind, _)| r == rank && kind == variant)
            .map(|(_, _, other)| other)
            .ok_or_else(|| "listed graphics state changed".to_owned())
    };

    // How many there are, before the first of them: a launcher shows it.
    let (n, what) = (todo.len(), "pipelines to make");
    let already = started.elapsed().as_secs_f64();
    eprintln!(
        "{}: 0 of {n} {what} (0%), {already:.0} s",
        pack_path.display()
    );
    let next = AtomicUsize::new(0);
    let (made0, loaded0) = pipeline::pipeline_counts();
    // Metal's are not in the library: how many it gave, new or from its cache.
    let given = AtomicUsize::new(0);
    let counts = || {
        if metal {
            return (given.load(Ordering::Relaxed) as u64, 0);
        }
        let (made, loaded) = pipeline::pipeline_counts();
        (made - made0, loaded - loaded0)
    };
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads.min(todo.len()))
            .map(|_| {
                s.spawn(|| {
                    while let Some(&job) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                        match materialize(job).and_then(Prebuild::make) {
                            Ok(()) => drop(given.fetch_add(1, Ordering::Relaxed)),
                            Err(why) => skip(why),
                        }
                    }
                })
            })
            .collect();
        crate::translate::report(pack_path, n, what, &next, started, &workers, || {
            let (made, loaded) = counts();
            if metal {
                format!("; {made} ready")
            } else {
                format!("; {made} made, {loaded} found in the library")
            }
        });
    });
    pipeline::save_pipeline_cache();
    let (made, loaded) = counts();
    let (in_pack, seconds) = (jobs.len(), started.elapsed().as_secs_f64());
    let result = if metal {
        format!("{made} of {n} ready for Metal")
    } else {
        format!(
            "{made} made, {} already in the library",
            listed + loaded as usize
        )
    };
    println!("pipelines    {in_pack} in the pack, {seconds:.1} s: {result}");
    let left = left.into_inner();
    if left > 0 {
        println!("  {left:>7}  left: not on the list of earlier runs");
    }
    for (why, n) in lock(&skipped).iter() {
        println!("  {n:>7}  skipped: {why}");
    }
    if require_list {
        check_listed(n, made)?;
    }
    Ok(())
}

// Leave the low ranks to the on-disk list, and usize::MAX to unlisted jobs.
const SUPPLEMENT: usize = usize::MAX / 2;

fn r7_supplement() -> HashMap<&'static str, usize> {
    include_str!("../../../launcher/app/Resources/first-pipelines.txt")
        .lines()
        .enumerate()
        .map(|(i, key)| (key, SUPPLEMENT + i))
        .collect()
}

fn listed_place(key: &str, extra: &HashMap<&str, usize>, lookup: impl FnOnce(&str) -> Option<usize>) -> Option<usize> {
    lookup(key).or_else(|| extra.get(key).copied())
}

/// The launcher marks preparation complete only on success. Entries that
/// cannot be matched to this pack are expected, but an empty match or a
/// failed build must leave the next launch free to retry.
fn check_listed(matched: usize, ready: u64) -> Result<()> {
    anyhow::ensure!(matched > 0, "no listed Metal pipelines matched the shader pack");
    anyhow::ensure!(
        ready == matched as u64,
        "incomplete Metal preparation ({ready} of {matched} listed pipelines ready)"
    );
    Ok(())
}

/// Runs `f` on every job, on `threads` threads.
fn each(jobs: &[Job], threads: usize, f: impl Fn(Job) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads.min(jobs.len()) {
            s.spawn(|| {
                while let Some(&job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    f(job);
                }
            });
        }
    });
}

/// The hash instructions each native program of a container starts with.
fn program_ids(bytes: &[u8]) -> Vec<([u8; 24], HwStage)> {
    let Ok(c) = Container::parse(bytes) else {
        return Vec::new();
    };
    let Some(part) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else {
        return Vec::new();
    };
    native_programs(part.data)
        .map(|programs| {
            (programs.iter())
                .filter_map(|p| Some((shaderpack::program_id(&p.code)?, p.stage)))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    /// A structurally valid container with one empty, unsupported part.
    fn synthetic_container() -> Vec<u8> {
        let mut bytes = vec![0; 44];
        bytes[..4].copy_from_slice(b"DXBC");
        bytes[0x14] = 1;
        bytes[0x18] = 44;
        bytes[0x1c] = 1;
        bytes[0x20] = 36;
        bytes[36..40].copy_from_slice(b"TEST");
        bytes
    }

    #[test]
    fn container_bytes_borrow_raw_and_trim_owned_storage_in_place() {
        use super::{Cow, Source, container_bytes, sgd5};
        let expected = synthetic_container();
        let mut file = expected.clone();
        file.extend_from_slice(b"following record");
        let raw = Source::Raw { offset: 0, data: &file };
        let Cow::Borrowed(bytes) = container_bytes(raw.bytes().unwrap()).unwrap() else {
            panic!("raw containers must borrow the file");
        };
        assert_eq!(bytes, expected.as_slice());
        assert_eq!(bytes.as_ptr(), file.as_ptr());

        // A single stored DEFLATE block in an SGD5 marker record.
        let len = u16::try_from(file.len()).unwrap();
        let n = 12 + 5 + u32::from(len);
        let mut record = vec![0, 0x41];
        for word in [n, 0x000d_dce7, n, u32::from(len)] {
            record.extend_from_slice(&word.to_le_bytes());
        }
        record.push(1);
        let length_at = record.len();
        record.extend_from_slice(&len.to_le_bytes());
        record.extend_from_slice(&(!len).to_le_bytes());
        record.extend_from_slice(&file);
        let packed = Source::Packed(sgd5::records(&record)[0]);
        let unpacked = packed.bytes().unwrap();
        assert!(matches!(&unpacked, Cow::Owned(_)));
        let allocation = unpacked.as_ptr();
        let Cow::Owned(bytes) = container_bytes(unpacked).unwrap() else {
            panic!("unpacked bytes must keep their allocation");
        };
        assert_eq!(bytes, expected);
        assert_eq!(bytes.as_ptr(), allocation);
        // A length that no longer matches its stored block is never indexed.
        record[length_at] ^= 1;
        assert!(Source::Packed(sgd5::records(&record)[0]).bytes().is_none());
    }

    #[test]
    fn container_bytes_reject_incomplete_inputs_and_index_skips_unsupported_parts() {
        use super::{Container, Cow, container_bytes, program_ids};
        let mut bytes = synthetic_container();
        assert!(Container::parse(&bytes).is_ok());
        assert!(program_ids(&bytes).is_empty());
        for n in 0..bytes.len() {
            assert!(container_bytes(Cow::Borrowed(&bytes[..n])).is_none());
            assert!(container_bytes(Cow::Owned(bytes[..n].to_vec())).is_none());
        }
        for size in [0u32, 31, 45, u32::MAX] {
            bytes[0x18..0x1c].copy_from_slice(&size.to_le_bytes());
            assert!(container_bytes(Cow::Borrowed(&bytes)).is_none());
            assert!(container_bytes(Cow::Owned(bytes.clone())).is_none());
        }
        bytes[0x18..0x1c].copy_from_slice(&44u32.to_le_bytes());
        bytes[0] = b'?';
        assert!(container_bytes(Cow::Borrowed(&bytes)).is_none());
    }

    #[test]
    fn r7_retains_learned_order_and_distinct_fallback_keys() {
        let extra = super::r7_supplement();
        let mut keys = extra.keys();
        let (a, b) = (keys.next().unwrap(), keys.next().unwrap());
        assert_eq!(super::listed_place(a, &extra, |_| Some(19)), Some(19));
        let fallback = |key| super::listed_place(key, &extra, |_| None);
        assert!(fallback(a).unwrap() >= super::SUPPLEMENT);
        assert_ne!(fallback(a), fallback(b));
        assert_eq!(fallback("unknown"), None);
        assert_eq!(super::listed_place(a, &Default::default(), |_| None), None);
    }

    #[test]
    fn repeated_native_program_uses_the_pack_owner_before_source_order() {
        use super::{HwStage::Ms, source_for};
        let early = (0, 4, Ms);
        let later = (0, 9, Ms);
        let other = (1, 2, Ms);
        let mut candidates = [(later, Some(42)), (other, Some(42)), (early, Some(11))];
        for _ in 0..2 {
            assert_eq!(source_for(&candidates, Some(42)), Some(later));
            assert_eq!(source_for(&candidates, Some(11)), Some(early));
            assert_eq!(source_for(&candidates, Some(99)), Some(early));
            assert_eq!(source_for(&candidates, None), Some(early));
            candidates.reverse();
        }
        assert_eq!(source_for(&[], None), None);
    }

    #[test]
    fn listed_alternatives_keep_originals_and_prefer_pack_records() {
        use super::{Job::Graphics, ListedVariant::*, order};
        let original = (4, None, Graphics(9));
        let dual = (7, Some(DualSource), Graphics(9));
        let depth = (12, Some(Depth16), Graphics(3));
        let max_off = (14, Some(MaxDepthOff), Graphics(8));
        let mut rows = vec![dual, depth, max_off, original, (4, Some(DualSource), Graphics(1)),
            (12, Some(Depth16), Graphics(5)), (4, None, Graphics(10)),
            (4, Some(MaxDepthOff), Graphics(2)), (14, Some(MaxDepthOff), Graphics(11))];
        for _ in 0..2 {
            let mut todo = rows.clone();
            order(&mut todo, true);
            assert_eq!(todo, [original, dual, depth, max_off]);
            rows.reverse();
        }
        let mut all = vec![(usize::MAX, None, Graphics(3)), (usize::MAX, None, Graphics(2))];
        order(&mut all, false);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].2, Graphics(3));
    }

    #[test]
    fn listed_preparation_requires_a_nonempty_completed_batch() {
        assert!(super::check_listed(0, 0).is_err());
        assert!(super::check_listed(14, 0).is_err());
        assert!(super::check_listed(14, 13).is_err());
        assert!(super::check_listed(14, 14).is_ok());
    }
}
