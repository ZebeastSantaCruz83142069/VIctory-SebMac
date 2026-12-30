//! Optional hints for Metal's partial sample masks. A hint never supplies a
//! shader or starts a base pipeline. We learn only compatible variants used
//! on distinct frames, excluding the pixel programs already made with their
//! base. A previous run can then request the exact same pipeline key early.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::{DIR, MetalHistory, valid_early_key, write_atomically};
use crate::mask_count::Binding;

pub(in crate::pipeline) const LIMIT: usize = 256;
type Key = [u8; 32];
const ROW: usize = 33; // Pipeline key, then age in runs (0 or 1).
const MAX_BYTES: usize = 32 + ROW * LIMIT;
static HISTORY: OnceLock<History> = OnceLock::new();

fn namespace(title: &[u8; 32], translation: &[u8; 32], flags: [u8; 3]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(b"VIctory Metal LOD needs v1");
    hash.update(title);
    hash.update(translation);
    hash.update(&flags);
    hash.finalize()
}

fn location(dir: &Path, root: Option<&Path>, space: blake3::Hash) -> Option<PathBuf> {
    let root = root?;
    if !root.is_absolute()
        || root.components().any(|c| c == std::path::Component::ParentDir)
        || dir != root.join("pipelines")
    {
        return None;
    }
    Some(dir.join(format!("lod-v1-{}.bin", &space.to_hex()[..32])))
}

fn check(space: blake3::Hash, rows: &[u8]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(space.as_bytes());
    hash.update(rows);
    hash.finalize()
}

fn encode(space: blake3::Hash, entries: &[(Key, u8)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(32 + ROW * entries.len());
    for (key, age) in entries {
        bytes.extend_from_slice(key);
        bytes.push(*age);
    }
    let digest = check(space, &bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}

fn decode(space: blake3::Hash, bytes: &[u8]) -> Option<Vec<(Key, u8)>> {
    if !(32 + ROW..=MAX_BYTES).contains(&bytes.len()) {
        return None;
    }
    let (rows, digest) = bytes.split_at(bytes.len() - 32);
    if !rows.len().is_multiple_of(ROW) || digest != check(space, rows).as_bytes() {
        return None;
    }
    let mut entries = Vec::with_capacity(rows.len() / ROW);
    let mut seen = HashSet::new();
    for row in rows.chunks_exact(ROW) {
        let key: Key = row[..32].try_into().ok()?;
        if !valid_early_key(std::str::from_utf8(&key).ok()?) || !seen.insert(key) || row[32] > 1 {
            return None;
        }
        entries.push((key, row[32]));
    }
    Some(entries)
}

fn read(path: &Path, space: blake3::Hash) -> io::Result<Vec<(Key, u8)>> {
    // File metadata requests can hang the Wine mount manager (#50).
    let mut file = std::fs::File::open(path)?;
    let mut bytes = [0u8; MAX_BYTES + 1];
    let mut n = 0;
    while n < bytes.len() {
        match file.read(&mut bytes[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    decode(space, &bytes[..n]).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[derive(Default)]
struct Hint {
    claimed: AtomicBool,
    counted: AtomicBool,
}

struct History {
    before: HashMap<Key, Hint>,
    first: [AtomicU64; 9],
    fresh: Vec<Key>,
    now: Mutex<HashSet<Key>>,
    changed: AtomicBool,
    path: PathBuf,
    space: blake3::Hash,
}

impl History {
    fn new(path: PathBuf, space: blake3::Hash, entries: Vec<(Key, u8)>) -> Self {
        Self {
            before: entries.iter().map(|&(key, _)| (key, Hint::default())).collect(),
            first: Default::default(),
            fresh: entries.into_iter().filter_map(|(key, age)| (age == 0).then_some(key)).collect(),
            now: Mutex::new(HashSet::with_capacity(LIMIT)),
            changed: AtomicBool::new(false),
            path,
            space,
        }
    }

    // Once per key and only from previous runs. A newly learned entry
    // cannot produce work in the run that observed it.
    fn claim(&self, key: &str) -> bool {
        self.before.get(key.as_bytes()).is_some_and(|hint| !hint.claimed.swap(true, Ordering::Relaxed))
    }

    fn remember(&self, key: &str) -> bool {
        let Ok(mut now) = self.now.try_lock() else { return false };
        if now.len() < LIMIT && valid_early_key(key)
            && let Ok(key) = Key::try_from(key.as_bytes())
            && now.insert(key)
        {
            self.changed.store(true, Ordering::Release);
        }
        true
    }

    // Serialized by MetalHistory. Clone only the small set under its lock.
    // Keep last run's absent entries for one more learned run, with all
    // currently observed entries taking priority.
    fn persist(&self, write: impl FnOnce(&[u8]) -> io::Result<()>) -> io::Result<Option<usize>> {
        if !self.changed.swap(false, Ordering::AcqRel) {
            return Ok(None);
        }
        let now = self.now.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut list: Vec<_> = now.iter().map(|&key| (key, 0)).collect();
        list.sort_unstable();
        let old = self.fresh.iter().filter(|key| !now.contains(*key));
        list.extend(old.take(LIMIT - list.len()).map(|&key| (key, 1)));
        if let Err(e) = write(&encode(self.space, &list)) {
            self.changed.store(true, Ordering::Release);
            return Err(e);
        }
        Ok(Some(list.len()))
    }
}

/// Open an optional local list for this executable. Require the explicit
/// cache root to match the pipeline directory already selected by the host.
/// No access from the prebuilder, or on the default path.
pub fn load(title: &[u8; 32]) {
    if std::env::var("VICTORY_METAL_LOD_HISTORY").as_deref() != Ok("1")
        || !crate::metal::on()
        || !crate::mask_count::all()
        || crate::pipeline::merge_draws()
    {
        return;
    }
    let Some(dir) = DIR.get() else { return };
    let root = std::env::var_os("VICTORY_CACHE_DIR").map(PathBuf::from);
    let flags = [
        u8::from(crate::pipeline::mesh_pull()),
        u8::from(crate::pipeline::link_mesh_outputs()),
        crate::pipeline::merge_mesh_rows(),
    ];
    let space = namespace(title, crate::shader_cache::translation_build(crate::translation_options()), flags);
    let Some(path) = location(dir, root.as_deref(), space) else {
        tracing::warn!("VICTORY_METAL_LOD_HISTORY: no matching explicit cache directory");
        return;
    };
    HISTORY.get_or_init(|| {
        let entries = match read(&path, space) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::warn!(error = %e, "VICTORY_METAL_LOD_HISTORY: discarded unusable list");
                Vec::new()
            }
        };
        tracing::info!(loaded = entries.len(), "VICTORY_METAL_LOD_HISTORY: exact partial mask pipelines");
        History::new(path, space, entries)
    });
}

pub(super) fn save(force: bool) {
    static TIMER: MetalHistory = MetalHistory::new();
    let Some(history) = HISTORY.get() else { return };
    if !force && !history.changed.load(Ordering::Acquire) {
        return;
    }
    let result = TIMER.save(force, Instant::now, || {
        history.persist(|bytes| {
            crate::make_dir(history.path.parent().expect("pipeline directory"))?;
            write_atomically(&history.path, &[bytes])
        })
    });
    match result {
        Ok(Some(saved)) => tracing::info!(saved, "VICTORY_METAL_LOD_HISTORY: saved exact partial mask pipelines"),
        Err(e) => tracing::warn!(error = %e, "VICTORY_METAL_LOD_HISTORY: save failed, will retry"),
        Ok(None) => {}
    }
}

pub(in crate::pipeline) fn has_prior() -> bool {
    HISTORY.get().is_some_and(|h| !h.before.is_empty())
}

pub(in crate::pipeline) fn claim(key: &str) -> bool {
    HISTORY.get().is_some_and(|h| h.claim(key))
}

pub(in crate::pipeline) fn log_first() {
    let Some(h) = HISTORY.get().filter(|h| !h.before.is_empty()) else { return };
    let [first_warm, first_other, first_base_urgent, first_unqueued, first_queued, first_building,
        first_failed, first_refused, first_incompatible] = h.first.each_ref().map(|n| n.load(Ordering::Relaxed));
    tracing::info!(
        first_warm, first_other, first_base_urgent, first_unqueued, first_queued, first_building,
        first_failed, first_refused, first_incompatible,
        "VICTORY_METAL_LOD_HISTORY: cumulative first partial binding per learned key"
    );
}

// Keep scheduling independent of measurement. Phase is per Pending, since a
// second instance of a learned key does not inherit the first one's variant.
// The key itself contributes at most once, even across multiple instances.
const QUEUED: u8 = 1;
const BUILDING: u8 = 2;
const FAILED: u8 = 3;
const COUNTED: u8 = 4;
const UNSEEN: u64 = u64::MAX;
const DONE: u64 = u64::MAX - 1;
pub(in crate::pipeline) struct Observation(AtomicU64, AtomicU8);

impl Observation {
    pub(in crate::pipeline) fn new() -> Self {
        Self(AtomicU64::new(UNSEEN), AtomicU8::new(0))
    }

    pub(in crate::pipeline) fn queued(&self) {
        self.1.fetch_max(QUEUED, Ordering::Relaxed);
    }

    pub(in crate::pipeline) fn started(&self) {
        self.1.fetch_max(BUILDING, Ordering::Relaxed);
    }

    pub(in crate::pipeline) fn failed(&self) {
        self.1.fetch_max(FAILED, Ordering::Relaxed);
    }

    pub(in crate::pipeline) fn binding(
        &self, key: &str, choice: Binding, urgent: &AtomicBool, preset: impl FnOnce() -> bool,
    ) {
        let Some(h) = HISTORY.get() else { return };
        if !h.before.is_empty() && self.1.load(Ordering::Relaxed) != COUNTED {
            self.first(h, key, choice, urgent.load(Ordering::Relaxed));
        }
        if choice == Binding::Ready && self.0.load(Ordering::Relaxed) != DONE {
            self.observe(h, key, crate::frame::current(), preset);
        }
    }

    fn first(&self, h: &History, key: &str, choice: Binding, urgent: bool) {
        let phase = self.1.swap(COUNTED, Ordering::Relaxed);
        if phase == COUNTED {
            return;
        }
        let Some(hint) = h.before.get(key.as_bytes()) else { return };
        if hint.counted.swap(true, Ordering::Relaxed) {
            return;
        }
        let i = match choice {
            Binding::Ready if phase == BUILDING => 0,
            Binding::Ready => 1,
            Binding::Pending if phase == QUEUED => 4,
            Binding::Pending if phase == BUILDING => 5,
            Binding::Pending if phase == FAILED => 6,
            Binding::Pending if urgent => 2,
            Binding::Pending => 3,
            Binding::Refused => 7,
            Binding::Geometry | Binding::Rectangle => 8,
        };
        h.first[i].fetch_add(1, Ordering::Relaxed);
    }

    fn observe(&self, h: &History, key: &str, frame: u64, preset: impl FnOnce() -> bool) {
        let previous = self.0.load(Ordering::Relaxed);
        if previous == DONE || previous == frame || frame >= DONE {
            return;
        }
        let next = if previous == UNSEEN && preset() { DONE } else { frame };
        // Contention with a snapshot or another binding costs at most this
        // frame's observation. No draw waits or issues cache I/O.
        if self.0.compare_exchange(previous, next, Ordering::Relaxed, Ordering::Relaxed).is_ok()
            && previous != UNSEEN && h.remember(key)
        {
            self.0.store(DONE, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "01020304050607080910111213141516";
    const B: &str = "01020304050607080910111213141517";
    const C: &str = "01020304050607080910111213141518";

    fn key(s: &str) -> Key {
        s.as_bytes().try_into().unwrap()
    }

    fn space() -> blake3::Hash {
        namespace(&[1; 32], &[2; 32], [1, 1, 8])
    }

    fn history(entries: Vec<(Key, u8)>) -> History {
        History::new(PathBuf::new(), space(), entries)
    }

    fn snapshot(h: &History) -> Vec<(Key, u8)> {
        let mut entries = Vec::new();
        h.persist(|bytes| {
            entries = decode(h.space, bytes).unwrap();
            Ok(())
        }).unwrap();
        entries
    }

    #[test]
    fn first_binding_measures_one_outcome_per_prior_key_independently_of_claim() {
        use Binding::*;
        let names: Vec<_> = (0..9).map(|i| format!("{i:032x}")).collect();
        let h = history(names.iter().map(|s| (key(s), 0)).collect());
        let cases = [
            (BUILDING, Ready, false), (0, Ready, true), (0, Pending, true),
            (0, Pending, false), (QUEUED, Pending, false), (BUILDING, Pending, false),
            (FAILED, Pending, false), (0, Refused, false), (BUILDING, Rectangle, false),
        ];
        for ((phase, choice, urgent), name) in cases.into_iter().zip(names) {
            let seen = Observation::new();
            if phase >= QUEUED { seen.queued(); }
            if phase >= BUILDING { seen.started(); }
            if phase >= FAILED { seen.failed(); }
            seen.first(&h, &name, choice, urgent);
            seen.started();
            seen.first(&h, &name, Geometry, true);
            Observation::new().first(&h, &name, Ready, false);
            assert!(h.claim(&name));
            assert!(!h.claim(&name));
        }
        Observation::new().first(&h, A, Ready, true);
        assert_eq!(h.first.each_ref().map(|n| n.load(Ordering::Relaxed)), [1; 9]);
    }

    #[test]
    fn namespace_requires_title_translation_settings_and_explicit_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("pipelines");
        assert!(location(&dir, None, space()).is_none());
        assert!(location(&dir, Some(Path::new(".")), space()).is_none());
        assert!(location(&dir, Some(&root.join("other")), space()).is_none());
        let up = root.join("other").join("..");
        assert!(location(&up.join("pipelines"), Some(&up), space()).is_none());
        let path = location(&dir, Some(root), space()).unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        let entries = [(key(A), 0), (key(B), 1)];
        let bytes = encode(space(), &entries);
        std::fs::create_dir_all(&dir).unwrap();
        write_atomically(&path, &[&bytes]).unwrap();
        assert_eq!(read(&path, space()).unwrap(), entries);
        for other in [
            namespace(&[3; 32], &[2; 32], [1, 1, 8]),
            namespace(&[1; 32], &[3; 32], [1, 1, 8]),
            namespace(&[1; 32], &[2; 32], [0, 1, 8]),
        ] {
            assert_ne!(location(&dir, Some(root), other).unwrap(), path);
            assert!(decode(other, &bytes).is_none());
        }
        std::fs::write(&path, [0u8; MAX_BYTES + 64]).unwrap();
        assert_eq!(read(&path, space()).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn corrupt_or_ambiguous_hints_are_rejected_as_a_whole() {
        let bytes = encode(space(), &[(key(A), 0), (key(B), 1)]);
        for n in 0..bytes.len() {
            assert!(decode(space(), &bytes[..n]).is_none());
            let mut damaged = bytes.clone();
            damaged[n] ^= 1;
            assert!(decode(space(), &damaged).is_none());
        }
        for invalid in [
            vec![],
            vec![(key(A), 0), (key(A), 1)],
            vec![(key(B), 2)],
            vec![([b'X'; 32], 0)],
            vec![([0xff; 32], 1)],
            vec![(key(A), 0); LIMIT + 1],
        ] {
            assert!(decode(space(), &encode(space(), &invalid)).is_none());
        }
    }

    #[test]
    fn only_compatible_repeated_nonpreset_keys_start_on_the_next_run() {
        let first = history(Vec::new());
        let seen = Observation::new();
        seen.observe(&first, A, 0, || false);
        seen.observe(&first, A, 0, || false);
        assert!(!first.changed.load(Ordering::Acquire));
        {
            let _snapshot = first.now.lock().unwrap();
            seen.observe(&first, A, 1, || false);
        }
        assert!(!first.changed.load(Ordering::Acquire));
        seen.observe(&first, A, 2, || false);
        let preset = Observation::new();
        for frame in 0..4 {
            preset.observe(&first, B, frame, || true);
        }
        assert!(!first.claim(A));
        let second = history(snapshot(&first));
        assert!(!second.claim(B));
        assert!(!second.claim(C));
        assert!(second.claim(A));
        assert!(!second.claim(A));
    }

    #[test]
    fn changes_during_save_survive_and_failed_writes_retry() {
        let h = history(vec![(key(B), 0), (key(C), 1)]);
        assert!(h.remember(A));
        let fail = h.persist(|_| Err(io::ErrorKind::PermissionDenied.into()));
        assert!(fail.is_err());
        h.persist(|bytes| {
            assert_eq!(decode(space(), bytes).unwrap(), [(key(A), 0), (key(B), 1)]);
            assert!(h.remember(C));
            Ok(())
        }).unwrap();
        assert_eq!(snapshot(&h), [(key(A), 0), (key(C), 0), (key(B), 1)]);
        assert!(snapshot(&h).is_empty());
    }

    #[test]
    fn bounded_current_keys_displace_older_hints() {
        let h = history(vec![(key(A), 0)]);
        for i in 0..LIMIT + 8 {
            assert!(h.remember(&format!("{i:032x}")));
        }
        let list = snapshot(&h);
        assert_eq!(list.len(), LIMIT);
        assert!(list.iter().all(|(k, age)| *age == 0 && *k != key(A)));
        assert_eq!(encode(space(), &list).len(), MAX_BYTES);
    }
}
