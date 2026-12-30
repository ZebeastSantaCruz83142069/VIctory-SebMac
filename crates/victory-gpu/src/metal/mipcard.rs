//! mac: the card side of the mip handles (`crate::mips`,
//! `VICTORY_MIPS_ON_CARD`), written for Metal. The
//! order it keeps is `crate::mips`'s ("Order").
//!
//! **A change's texture** ([`Hosted`]): a Metal texture of the levels from
//! the change's first on (`crate::metal::texture::for_handle`), with no title
//! memory behind it: no write-watch tracker, no checksum, never refreshed,
//! never resized, not in the table by memory. Made by the first that needs
//! it (the detiling of a read on a storage worker, or the drain).
//!
//! **The registry** by handle: the texture shown, and the heap slots made at
//! the handle. A handle shows nothing until the drain that records its
//! first exchange; a slot made before that is null and is written at that
//! drain. A slot made between a later completion and its drain gets the
//! texture shown before.
//!
//! **The drain** ([`drain`], on the submit thread, ahead of the frame's
//! lists and ahead of `crate::descriptor::metal::take_late` in the same
//! stream): the uploads and card copies in the order queued, and at each
//! exchange the slots showing the handle are given their new entries late,
//! written by the GPU after those copies. Work the GPU already has reads
//! the old entry and the old texture, which each slot held until now and
//! the late entry holds until the GPU has run it; lists submitted after
//! read the new one, filled ahead of them. This is what the earlier own
//! attempt (`VICTORY_METAL_TEX_VIEW_LEVELS`) lacked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use victory_formats::texture::{Dimension, Layout};

#[cfg(windows)]
use super::Stream;
#[cfg(windows)]
use super::texture::{MetalTexture, Staging};
#[cfg(windows)]
use crate::mips::Op;
#[cfg(windows)]
use crate::mips::mip_ahead;
use crate::resource::ResourceDesc;

/// A placed resource description as it is compared: words 1 and 13 are
/// struct padding where the title leaves stack values.
pub(crate) fn desc_key(desc: &[u32; 14]) -> [u32; 14] {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    key
}

/// The first level a placed texture's view shows:
/// every view kind with levels has it in the same word, and the title's
/// rewrite after a mip swap writes it into each.
pub(crate) fn first_mip(view: &[u32]) -> u32 {
    match *view {
        [_, 4 | 5 | 8 | 9 | 10, _, _, first, ..] => first.min(15),
        _ => 0,
    }
}

fn resource_desc(key: &[u32; 14]) -> ResourceDesc {
    // SAFETY: 56 bytes in the description's layout.
    unsafe { key.as_ptr().cast::<ResourceDesc>().read_unaligned() }
}

/// The console layout of plane 0 of a texture of description `desc`
/// (words); none for a buffer or a description the layout library does not
/// know.
pub(crate) fn placed_layout(desc: &[u32; 14]) -> Option<Layout> {
    let d = resource_desc(desc);
    if d.dimension == 1 {
        return None;
    }
    Some(crate::resource::texture_layout(&d)?.planes.first()?.layout.clone())
}

/// A handle's texture of one description from one first level: the full
/// description's console layout, which says where a read's levels lie.
pub(crate) struct Shape {
    layout: Layout,
    key: [u32; 14],
    first: u32,
}

impl Shape {
    pub(crate) fn layout(&self) -> &Layout {
        &self.layout
    }
}

type Shapes = HashMap<([u32; 14], u32), Option<Arc<Shape>>>;
static SHAPES: Mutex<Option<Shapes>> = Mutex::new(None);

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on; none where the layout library does not know the
/// description, or it has no such level. One per description and level for
/// the run (the title has a few hundred classes).
pub(crate) fn handle_shape(key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    let mut shapes = SHAPES.lock().unwrap_or_else(|e| e.into_inner());
    shapes
        .get_or_insert_with(HashMap::new)
        .entry((*key, first))
        .or_insert_with(|| {
            let layout = placed_layout(key)?;
            (first < layout.desc.mips).then(|| Arc::new(Shape { layout, key: *key, first }))
        })
        .clone()
}

/// A change's texture: the levels from `first` on of the description `key`.
pub(crate) struct Hosted {
    /// All uploads and copies precede this texture in the ordered stream.
    pub(crate) recorded: std::sync::atomic::AtomicBool,
    /// The source of a copy failed at the drain, after the change was
    /// accepted. Even a destination allocated for its own new levels
    /// cannot be published or supply another change in that case.
    #[cfg(windows)]
    lost_copy: std::sync::atomic::AtomicBool,
    key: [u32; 14],
    first: u32,
    mips: u32,
    /// Array slices (1 for a volume, whose depth is `depth`).
    slices: u32,
    width: u32,
    height: u32,
    depth: u32,
    /// The bytes of its levels as they are uploaded.
    bytes: u64,
    #[cfg(windows)]
    texture: OnceLock<Option<Arc<MetalTexture>>>,
    #[cfg(windows)]
    making: Mutex<()>,
}

static PREVIEWS: AtomicU64 = AtomicU64::new(0);
static FINER_PREVIEWS: AtomicU64 = AtomicU64::new(0);
static FINER_CHECKS: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
static MADE_BYTES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the levels uploaded into them: what the reads brought, without
/// the levels copied on the card.
static UPLOADED: AtomicU64 = AtomicU64::new(0);
static GONE: AtomicU64 = AtomicU64::new(0);
static GONE_BYTES: AtomicU64 = AtomicU64::new(0);
static NOT_MADE: AtomicU64 = AtomicU64::new(0);

impl Hosted {
    /// A texture of `shape`, not made yet.
    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        let l = &shape.layout;
        let three_d = l.desc.dimension == Dimension::Tex3d;
        let slices = if three_d { 1 } else { l.slices };
        let bytes: u64 = (shape.first..l.desc.mips)
            .map(|level| {
                let m = &l.mips[level as usize];
                u64::from(m.width)
                    * u64::from(l.desc.element_bytes)
                    * u64::from(m.height)
                    * u64::from(l.subresource_depth(level))
                    * u64::from(slices)
            })
            .sum();
        Some(Arc::new(Hosted {
            recorded: std::sync::atomic::AtomicBool::new(false),
            #[cfg(windows)]
            lost_copy: std::sync::atomic::AtomicBool::new(false),
            key: shape.key,
            first: shape.first,
            mips: l.desc.mips,
            slices,
            width: l.desc.width,
            height: l.desc.height,
            depth: if three_d { l.desc.depth.max(1) } else { 1 },
            bytes,
            #[cfg(windows)]
            texture: OnceLock::new(),
            #[cfg(windows)]
            making: Mutex::new(()),
        }))
    }

    /// Whether it holds title level `level` of slice `slice`.
    pub(crate) fn holds(&self, level: u32, slice: u32) -> bool {
        level >= self.first && level < self.mips && slice < self.slices
    }

    /// A source for a smaller immutable level set. The destination will
    /// have a new allocation at its requested base, exactly as for an upload.
    pub(crate) fn can_copy_tail(&self, key: &[u32; 14], source: u32, first: u32) -> bool {
        let d = resource_desc(key);
        self.key == *key
            && self.first == source && source < first && first < self.mips
            && self.mips == u32::from(d.mip_levels)
            && self.slices == 1 && self.depth == 1
            && d.dimension == 3 && d.depth_or_array_size == 1 && d.sample_count == 1
            && d.flags & 15 == 0
            && (1..=16384).contains(&d.width) && (1..=16384).contains(&d.height)
            && self.bytes <= 8 << 20
            && super::format::compressed(super::format::pixel(crate::resource::pc_format(d.format)))
            && self.recorded.load(std::sync::atomic::Ordering::Acquire)
            && !self.unmade()
    }

    /// The texels of title level `level`, `depth` slices deep.
    pub(crate) fn texels(&self, level: u32, depth: u32) -> [u32; 3] {
        [(self.width >> level).max(1), (self.height >> level).max(1), depth.max(1)]
    }

    /// The Metal texture, made here if it is not yet; none: Metal made none.
    #[cfg(windows)]
    pub(crate) fn texture(&self) -> Option<&Arc<MetalTexture>> {
        if let Some(ready) = self.texture.get() {
            return ready.as_ref();
        }
        mip_ahead::get_or_make(&self.texture, &self.making, mip_ahead::on(), mip_ahead::met, || {
            let made = self.allocate();
            if made.is_none() {
                NOT_MADE.fetch_add(1, Relaxed);
            }
            made
        })
    }

    #[cfg(windows)]
    fn allocate(&self) -> Option<Arc<MetalTexture>> {
        let t = super::texture::for_handle(&resource_desc(&self.key), self.first)?;
        MADE.fetch_add(1, Relaxed);
        MADE_BYTES.fetch_add(self.bytes, Relaxed);
        Some(Arc::new(t))
    }

    /// Predict the ordinary single-image BC reads only. The byte budget
    /// uses the size of a tight upload, which excludes extra MSAA storage.
    #[cfg(windows)]
    pub(crate) fn eligible_ahead(&self) -> bool {
        let d = resource_desc(&self.key);
        d.dimension == 3
            && d.depth_or_array_size == 1
            && d.sample_count == 1
            && d.flags & 7 == 0
            && (1..=16384).contains(&d.width)
            && (1..=16384).contains(&d.height)
            && super::format::compressed(super::format::pixel(crate::resource::pc_format(d.format)))
    }

    /// An empty texture only. Its upload and publication still require the drain.
    #[cfg(windows)]
    pub(crate) fn prepare(&self) -> mip_ahead::Attempt {
        mip_ahead::prepare(&self.texture, &self.making, || self.allocate())
    }

    /// Whether Metal was asked for it yet (it made one or none).
    #[cfg(windows)]
    pub(crate) fn asked(&self) -> bool {
        self.texture.get().is_some()
    }

    /// Metal was asked for it and made none.
    #[cfg(all(test, windows))]
    pub(crate) fn refuse_for_test(&self) {
        assert!(self.texture.set(None).is_ok(), "it was asked for already");
    }

    /// The drain cannot use a texture with a missing input, even when its
    /// own allocation succeeded. A failed allocation stays in the OnceLock.
    #[cfg(windows)]
    fn for_drain(&self) -> Option<&Arc<MetalTexture>> {
        if self.lost_copy.load(std::sync::atomic::Ordering::Acquire) { None } else { self.texture() }
    }

    /// Whether an allocation or a required copy has already failed.
    pub(crate) fn unmade(&self) -> bool {
        #[cfg(windows)]
        { self.lost_copy.load(std::sync::atomic::Ordering::Acquire) || matches!(self.texture.get(), Some(None)) }
        #[cfg(not(windows))]
        { false }
    }

    /// Its bytes on the card; none for one Metal did not make.
    pub(crate) fn bytes(&self) -> Option<u64> {
        (!self.unmade()).then_some(self.bytes)
    }
}

#[cfg(windows)]
impl Drop for Hosted {
    fn drop(&mut self) {
        if matches!(self.texture.get(), Some(Some(_))) {
            GONE.fetch_add(1, Relaxed);
            GONE_BYTES.fetch_add(self.bytes, Relaxed);
        }
    }
}

/// Can a new view use exactly this backing now? Never wait for a
/// pending transfer or accept a preview from another handle.
pub(crate) fn published(handle: u64, hosted: &Arc<Hosted>) -> bool {
    REGISTRY.try_lock().ok().is_some_and(|r| {
        r.as_ref()
            .and_then(|all| all.get(&handle))
            .and_then(|e| e.shown.as_ref())
            .is_some_and(|shown| Arc::ptr_eq(shown, hosted))
    })
}

/// A heap slot made at a handle: the record key it was made from and its
/// view (unordered, resource description, view description with the handle).
/// An unordered view takes one mip from word 2, a shader view a range from word 4.
#[derive(Clone, Copy)]
struct Slot {
    key: u64,
    unordered: bool,
    // True only after writing an exact preview to this particular slot.
    bound: bool,
    resource: [u32; 14],
    desc: [u32; 16],
}

#[derive(Default)]
struct Entry {
    /// Weak so a queued handle cannot extend the cache budget.
    preview: std::sync::Weak<Hosted>,
    /// The preview is the exact store hit for this handle's first change.
    exact: bool,
    /// A first exchange can lack pieces. It still belongs to this handle
    /// for gap repair but cannot supply another view's missing levels.
    partial: bool,
    shown: Option<Arc<Hosted>>,
    /// mac: the frame (plus one) a slot was first made null at this handle while it showed nothing; 0: none.
    first_null: u64,
    /// mac: which texture of the title's the handle's levels are (its mip file's path hash and texinfo index), 0
    /// when it has no name: two handles with the same are two level sets of one texture.
    ident: u64,
    /// By heap (its address) and index.
    slots: HashMap<(usize, u32), Slot>,
}

static REGISTRY: Mutex<Option<HashMap<u64, Entry>>> = Mutex::new(None);

/// mac: by [`Entry::ident`], the handle that last began showing a texture of it. Taken under the registry's lock
/// or alone, never the other way round.
static BY_IDENT: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

fn with_by_ident<R>(f: impl FnOnce(&mut HashMap<u64, u64>) -> R) -> R {
    f(BY_IDENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

fn with_registry<R>(f: impl FnOnce(&mut HashMap<u64, Entry>) -> R) -> R {
    f(REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

/// `handle` is handed out: known from here on, showing nothing, so that a
/// slot made at it before its first exchange is noted and written then.
pub(crate) fn handle_made(handle: u64, ident: u64, ready: Option<(std::sync::Weak<Hosted>, bool)>) {
    with_registry(|r| {
        let e = r.entry(handle).or_default();
        e.ident = ident;
        (e.preview, e.exact) = ready.unwrap_or_default();
    });
}

/// `hosted` will be `handle`'s texture at the drain that takes its exchange
/// (`crate::mips`, `exchange`, under the queue's lock, with the exchange's
/// op queued behind it): nothing changes here, the drain does it
/// ([`drain`]), so that no slot is made at a texture whose copies are not
/// recorded yet.
pub(crate) fn handle_shows(handle: u64, _key: [u32; 14], _first: u32, _shape: Arc<Shape>, _hosted: Arc<Hosted>) {
    let _ = handle;
}

/// `handle` is released: it shows nothing, and its slots are forgotten
/// (each keeps the texture it shows until the title writes it again).
pub(crate) fn handle_released(handle: u64) {
    let gone = with_registry(|r| {
        let gone = r.remove(&handle);
        if let Some(e) = &gone
            && e.ident != 0
        {
            with_by_ident(|b| {
                if b.get(&e.ident) == Some(&handle) {
                    b.remove(&e.ident);
                }
            });
        }
        gone
    });
    drop(gone);
}

/// mac: a slot was made null at `handle` because it shows nothing yet (black until its first exchange).
pub(crate) fn note_null(handle: u64) {
    with_registry(|r| {
        if let Some(e) = r.get_mut(&handle)
            && e.first_null == 0
        {
            e.first_null = crate::frame::current() + 1;
        }
    });
}

/// mac: handles that first showed a texture after slots were made null at them, by the frames from the first
/// such slot to the exchange: 0, 1, 2-3, 4-15, 16 and more.
static NULL_WAITS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn note_null_wait(frames: u64) {
    let bucket = match frames {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=15 => 3,
        _ => 4,
    };
    NULL_WAITS[bucket].fetch_add(1, Relaxed);
}

/// mac: [`NULL_WAITS`] since the last call.
pub(crate) fn take_null_waits() -> [u64; 5] {
    std::array::from_fn(|i| NULL_WAITS[i].swap(0, Relaxed))
}

// The store only indexes complete chains by file, texture index and description.
// A different handle may already be showing a coarse tail of the same asset.
// Restrict replacement to a strict superset with a recorded upload. Never
// redirect writable views or exchange operations to a shared cached texture.
#[cfg(any(windows, test))]
fn finer_preview(read_only: bool, candidate: &Hosted, current: &Hosted) -> bool {
    read_only
        && candidate.key == current.key
        && candidate.first < current.first
        && current.first < current.mips
        && candidate.mips == current.mips
        && candidate.slices == current.slices
        && (candidate.width, candidate.height, candidate.depth) == (current.width, current.height, current.depth)
        && candidate.recorded.load(std::sync::atomic::Ordering::Acquire)
}

// Only ordinary single-slice 2D SRVs spanning the exact chain. With a
// matching BC format and identity mapping, MetalTexture::view returns the
// existing texture directly. No extra view allocation can fail here.
#[cfg(any(windows, test))]
fn exact_srv(e: &Entry, h: &Hosted, resource: &[u32; 14], srv: &[u32; 16]) -> bool {
    let d = resource_desc(&h.key);
    e.exact && e.ident != 0 && e.shown.is_none()
        && h.key == desc_key(resource)
        && d.dimension == 3 && d.depth_or_array_size == 1 && d.sample_count == 1
        && u32::from(d.mip_levels) == h.mips
        && h.slices == 1 && h.depth == 1 && h.first < h.mips
        && srv[1] == 4 && matches!(srv[2], 0 | 0x1688)
        // MetalTexture::view clamps a base below the first resident mip to
        // that mip. The end is still relative to the original SRV base.
        && srv[4] <= h.first && (srv[5] == 0 || srv[5] >= h.mips - srv[4])
        && srv[6] == 0 && srv[7] == 0
}

// A full, single-slice, read-only 2D view can keep a complete level
// set through a failed first read. Never allocate a texture for this
// fallback, or let it become the handle's source for a later card copy.
#[cfg(windows)]
fn complete_stand_in(
    h: &Hosted, own: &Hosted, resource: &[u32; 14], srv: &[u32; 16],
) -> Option<Arc<MetalTexture>> {
    if h.key != own.key || h.key != desc_key(resource)
        || !h.recorded.load(std::sync::atomic::Ordering::Acquire)
        || h.unmade() || h.slices != 1 || h.depth != 1 || h.first >= h.mips
        || srv[1] != 4 || !matches!(srv[2], 0 | 0x1688) || srv[4] >= h.mips
        || (srv[5] != 0 && srv[5] < h.mips - srv[4]) || srv[6] != 0 || srv[7] != 0
    {
        return None;
    }
    let d = resource_desc(&h.key);
    let t = h.texture.get()?.as_ref()?;
    (d.dimension == 3 && d.depth_or_array_size == 1 && d.sample_count == 1
        && u32::from(d.mip_levels) == h.mips && d.flags & 15 == 0
        && t.card && !t.target && t.drop == h.first && t.mips == h.mips
        && (srv[0] == 0 || super::format::pixel(crate::resource::pc_format(srv[0])) == t.format))
        .then(|| t.clone())
}

/// A slot can outlive its original handle. Even an identical content
/// name must not carry a texture of a different shape into the next view.
/// The dimensions describe the original resource, before resident mip drops.
#[cfg(windows)]
pub(crate) fn same_mip_shape(t: &MetalTexture, resource: &[u32; 14]) -> bool {
    let d = resource_desc(resource);
    t.card && d.format == t.console_format && d.width == u64::from(t.width)
        && d.height.max(1) == t.height && u32::from(d.mip_levels).max(1) == t.mips
        && d.sample_count.max(1) == t.samples
        && u32::from(d.depth_or_array_size).max(1) == t.depth_or_layers
        && (d.dimension == 4) == (t.kind == super::texture::kind::THREE)
}

/// A normal, full SRV may still hold its last complete texture after
/// the source handle and even its cache entry have been released. Use
/// only a direct read-only binding with matching live dimensions. No
/// new owner is added to the store and the chain stays partial.
#[cfg(windows)]
fn held_stand_in(t: &MetalTexture, own: &Hosted, resource: &[u32; 14], srv: &[u32; 16]) -> bool {
    let d = resource_desc(&own.key);
    own.key == desc_key(resource)
        && d.dimension == 3 && d.depth_or_array_size == 1 && d.sample_count == 1 && d.flags & 15 == 0
        && d.format == t.console_format && u32::from(d.mip_levels) == t.mips
        && d.width == u64::from(t.width) && d.height == t.height
        && t.card && !t.target && t.usage & 2 == 0 && t.drop < t.mips
        && t.samples == 1 && t.kind == super::texture::kind::TWO && t.depth_or_layers == 1
        && srv[1] == 4 && matches!(srv[2], 0 | 0x1688) && srv[4] <= t.drop
        && (srv[5] == 0 || srv[5] >= t.mips - srv[4]) && srv[6] == 0 && srv[7] == 0
        && (srv[0] == 0 || super::format::pixel(crate::resource::pc_format(srv[0])) == t.format)
}

/// mac: the texture `handle` shows now (none before its first exchange) and its [`Entry::ident`]. With `stand_in`,
/// a handle that shows none yet gets the texture another handle of the same texture of the title's shows (another
/// level set of it), and says so (the third value). Without an SRV only
/// the handle's own texture is eligible and the returned identity is zero.
#[cfg(all(windows, test))]
pub(crate) fn shown_and_ident(
    handle: u64, stand_in: bool, srv: Option<(&[u32; 14], &[u32; 16])>,
) -> (Option<Arc<MetalTexture>>, u64, bool) {
    shown_in_slot(handle, stand_in, srv, |_| None)
}

/// Only call the holder when an incomplete read lacks another compatible
/// backing. The caller already holds the slot stripe for the entire lookup.
#[cfg(windows)]
pub(crate) fn shown_in_slot<'a>(
    handle: u64, stand_in: bool, srv: Option<(&[u32; 14], &[u32; 16])>,
    previous: impl FnOnce(u64) -> Option<&'a Arc<MetalTexture>>,
) -> (Option<Arc<MetalTexture>>, u64, bool) {
    let read_only = srv.is_some();
    let visible = |e: &Entry| Some(e.shown.as_ref()?.texture()?.clone());
    with_registry(|r| {
        let Some(e) = r.get(&handle) else { return (None, 0, false) };
        // The same identity can also retain a previous heap entry. In
        // particular never let a UAV borrow an SRV, or leave a writable
        // view eligible for a subsequent SRV to keep.
        if !read_only {
            return (visible(e), 0, false);
        }
        let ident = e.ident;
        if let Some(t) = visible(e) {
            if e.partial {
                // Leave the original completion and its retry bookkeeping
                // intact. Reuse a complete view only until recovery.
                if stand_in && ident != 0
                    && let Some((resource, view)) = srv
                    && let Some(own) = e.shown.as_deref()
                {
                    let valid = |h: &Hosted| complete_stand_in(h, own, resource, view);
                    let prior = with_by_ident(|b| b.get(&ident).copied())
                        .and_then(|other| r.get(&other))
                        .filter(|o| !o.partial && o.ident == ident)
                        .and_then(|o| o.shown.as_deref()).and_then(valid);
                    if let Some(old) = prior.or_else(|| e.preview.upgrade().as_deref().and_then(valid)) {
                        return (Some(old), ident, true);
                    }
                    if let Some(old) = previous(ident)
                        && held_stand_in(old, own, resource, view)
                    {
                        return (Some(old.clone()), ident, true);
                    }
                }
                return (Some(t), 0, false);
            }
            return (Some(t), ident, false);
        }
        if !stand_in || ident == 0 {
            return (None, ident, false);
        }
        let other = with_by_ident(|b| b.get(&ident).copied());
        // Path and index alone do not imply layout compatibility. Match
        // Store::find even before the first drain, including for a sibling
        // which became visible after this handle was handed out.
        let Some((resource, _)) = srv else { return (None, 0, false) };
        let alternate = other.filter(|&o| o != handle).and_then(|o| r.get(&o))
            .filter(|o| o.ident == ident && !o.partial)
            .filter(|o| o.shown.as_ref().is_some_and(|h| h.key == desc_key(resource)));
        let t = alternate.and_then(visible);
        static FINER: OnceLock<bool> = OnceLock::new();
        if t.is_some()
            && let Some((resource, view)) = srv
            && *FINER.get_or_init(|| std::env::var("VICTORY_MIP_FINE_PREVIEW").as_deref() == Ok("1"))
            && let Some(current) = alternate.and_then(|o| o.shown.as_deref())
            && let Some(candidate) = e.preview.upgrade()
        {
            FINER_CHECKS.fetch_add(1, Relaxed);
            static TRACE: OnceLock<bool> = OnceLock::new();
            static SAMPLES: AtomicU64 = AtomicU64::new(0);
            if *TRACE.get_or_init(|| crate::switch::on("VICTORY_MIP_VIEW_TRACE"))
                && finer_preview(read_only, &candidate, current)
                && SAMPLES.fetch_add(1, Relaxed) < 8
            {
                tracing::info!(exact=e.exact, first=candidate.first, levels=candidate.mips,
                    old=current.first, key=?candidate.key, desc=?desc_key(resource),
                    srv=?&view[..8], "mips: candidate view");
            }
            if exact_srv(e, &candidate, resource, view)
                && finer_preview(read_only, &candidate, current)
                && current.recorded.load(std::sync::atomic::Ordering::Acquire)
                && let Some(texture) = candidate.texture.get().and_then(Option::as_ref)
                && texture.card && !texture.target && texture.drop == candidate.first && texture.mips == candidate.mips
                && super::format::compressed(texture.format)
                && (view[0] == 0 || super::format::pixel(crate::resource::pc_format(view[0])) == texture.format)
            {
                FINER_PREVIEWS.fetch_add(1, Relaxed);
                return (Some(texture.clone()), ident, true);
            }
        }
        if t.is_none() && read_only
            && let Some(h) = e.preview.upgrade()
            && h.key == desc_key(resource)
            && let Some(t) = h.texture()
        {
            PREVIEWS.fetch_add(1, Relaxed);
            return (Some(t.clone()), ident, true);
        }
        let stood = t.is_some();
        (t, ident, stood)
    })
}

/// Register before resolving the view, even if the exchange is concurrent.
/// Return whether the resolved entry could be this handle's exact preview.
pub(crate) fn slot_made(handle: u64, heap: usize, index: u32, key: u64, unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> bool {
    with_registry(|r| {
        let Some(e) = r.get_mut(&handle) else { return false };
        e.slots.insert((heap, index), Slot { key, unordered, bound: false, resource: *resource, desc: *desc });
        !unordered && e.exact && e.shown.is_none()
    })
}

/// Called after a successful full SRV write while still under the slot's
/// stripe. A busy registry or a concurrent exchange takes the normal path.
/// The identity alone cannot prove this: a different handle can have the
/// same identity and be preferred over the exact preview.
#[cfg(windows)]
pub(crate) fn preview_bound(handle: u64, heap: usize, index: u32, key: u64, used: &Arc<MetalTexture>) {
    let Ok(mut guard) = REGISTRY.try_lock() else { return };
    let Some(e) = guard.as_mut().and_then(|r| r.get_mut(&handle)) else { return };
    if e.shown.is_some() || !e.exact {
        return;
    }
    let Some(slot) = e.slots.get(&(heap, index)) else { return };
    if slot.key != key || slot.unordered {
        return;
    }
    let Some(h) = e.preview.upgrade() else { return };
    if h.texture.get().and_then(Option::as_ref).is_some_and(|t| Arc::ptr_eq(t, used))
        && exact_srv(e, &h, &slot.resource, &slot.desc)
        && let Some(slot) = e.slots.get_mut(&(heap, index))
    {
        slot.bound = true;
    }
}

/// The slots of `stale`, each as it was when noted from that record, show
/// `handle` no longer: forgotten, but for one noted again since from another
/// record, which shows it.
#[cfg(windows)]
fn forget_slots(handle: u64, stale: &[((usize, u32), u64)]) {
    if stale.is_empty() {
        return;
    }
    with_registry(|r| {
        let Some(e) = r.get_mut(&handle) else { return };
        for (at, key) in stale {
            if e.slots.get(at).is_some_and(|slot| slot.key == *key) {
                e.slots.remove(at);
            }
        }
    });
}

/// Frames between two lines.
const LINE_FRAMES: u64 = 600;
static LINE_AT: AtomicU64 = AtomicU64::new(0);

/// Records what waits for the handles (`crate::mips::take`) into `stream`,
/// in order: uploads, card copies, and at each exchange the late entries of
/// the slots showing the handle (queued for `take_late`, which the caller
/// runs on the same stream after this). The staging memory to keep until
/// the GPU ran the stream, and how many ops it holds, for [`drained`]. One at
/// a time from here until then (`crate::metal::queue::hold_late`): two
/// streams keep the ops' order.
#[cfg(windows)]
pub(crate) fn drain(stream: &mut Stream) -> (Vec<Staging>, u64) {
    if !crate::mips::pending() {
        return (Vec::new(), 0);
    }
    crate::mips::submission();
    let _burst = mip_ahead::seal();
    let ops = crate::mips::take();
    let n = ops.len() as u64;
    (record(stream, ops), n)
}

/// Once a submission with the switch on: the lines, every so many frames.
#[cfg(windows)]
pub(crate) fn tick() {
    let frame = crate::frame::current();
    let last = LINE_AT.load(Relaxed);
    if frame >= last + LINE_FRAMES && LINE_AT.compare_exchange(last, frame, Relaxed, Relaxed).is_ok() {
        crate::mips::line(frame - last);
    }
}

/// The stream [`drain`] recorded `n` ops into is queued.
#[cfg(windows)]
pub(crate) fn drained(n: u64) {
    crate::mips::queued(n);
}

/// Whether a submission must [`drain`] or wait for another's
/// (`crate::mips::pending`).
#[cfg(windows)]
pub(crate) fn pending() -> bool {
    crate::mips::pending()
}

#[cfg(windows)]
fn record(stream: &mut Stream, ops: impl IntoIterator<Item = Op>) -> Vec<Staging> {
    let mut staging = Vec::new();
    let mut remade = 0u64;
    // Drain-local scratch. Snapshot each handle under the registry
    // lock, then rebuild outside it. No texture or heap reference is
    // retained by either list, only descriptor words and keys.
    let mut slots: Vec<((usize, u32), Slot)> = Vec::new();
    let mut stale = Vec::new();
    let mut batch = crate::descriptor::metal::MipBatch::default();
    for op in ops {
        match op {
            Op::Upload { into, buffer, staging: memory, pieces } => {
                if let Some(t) = into.texture() {
                    let bytes = |p: &crate::mips::Piece| p.image * u64::from(p.size[2]);
                    UPLOADED.fetch_add(pieces.iter().map(bytes).sum(), Relaxed);
                    for p in &pieces {
                        stream.upload(buffer, p.offset, p.row, p.image, t.handle, p.level - into.first, p.slice, [0; 3], p.size);
                    }
                }
                staging.push(memory);
            }
            Op::Copy { from, into, pieces } => {
                // A dependency may have failed in this very drain. Propagate
                // that state through queued growths, drops and cache hits.
                let Some(a) = from.for_drain() else {
                    into.lost_copy.store(true, std::sync::atomic::Ordering::Release);
                    continue;
                };
                if let Some(b) = into.for_drain() {
                    for (level, slice) in pieces {
                        let size = into.texels(level, into.depth >> level);
                        stream.copy_texture((a.handle, level - from.first, slice), [0; 3], size, (b.handle, level - into.first, slice), [0; 3]);
                    }
                }
            }
            Op::Shows { handle, hosted, whole, asked } => {
                // If a late allocation or copy failed, leave the preceding
                // texture and its slots alone. The store and gap repair see
                // the failed chain as unmade. A later valid exchange can
                // still update every slot through the ordinary path.
                if hosted.for_drain().is_none() {
                    continue;
                }
                hosted.recorded.store(true, std::sync::atomic::Ordering::Release);
                if let Some(asked) = asked {
                    note_delivery(asked.elapsed());
                }
                slots.clear();
                with_registry(|r| match r.get_mut(&handle) {
                    // Released since: nothing shows it.
                    None => (),
                    Some(e) => {
                        if e.shown.is_none() && e.first_null != 0 {
                            note_null_wait(crate::frame::current().saturating_sub(e.first_null - 1));
                        }
                        // Inspired by Florida Driving Sim v1.5.0, mipcard::record
                        // (NOTICE.md). Prove the binding per slot, since another
                        // handle can win resolution here.
                        // The weak reference keeps this allocation's identity
                        // unique. Only the first whole exchange can elide a
                        // write. Keep the slot registered for later changes.
                        let exact = whole && e.shown.is_none() && e.exact
                            && e.preview.as_ptr() == Arc::as_ptr(&hosted);
                        if whole {
                            if e.ident != 0 {
                                with_by_ident(|b| b.insert(e.ident, handle));
                            }
                            e.preview = std::sync::Weak::new();
                        } else if e.ident != 0 {
                            with_by_ident(|b| {
                                if b.get(&e.ident) == Some(&handle) {
                                    b.remove(&e.ident);
                                }
                            });
                        }
                        e.partial = !whole;
                        e.shown = Some(hosted);
                        slots.extend(e.slots.iter().filter(|(_, s)| !exact || !s.bound).map(|(&at, &slot)| (at, slot)));
                    }
                });
                // Outside the registry's lock: a making takes its heap's
                // stripe lock, then the registry's ([`shown`], [`slot_made`]).
                stale.clear();
                remade += crate::descriptor::metal::remake_mip(&mut batch, &slots, &mut stale, |slot| {
                    (slot.key, slot.unordered, &slot.resource, &slot.desc)
                });
                forget_slots(handle, &stale);
            }
        }
    }
    if remade > 0 {
        crate::mips::remade(remade);
    }
    staging
}

/// How long changes that read took, from the title's asking for the levels
/// to the submission that shows them (ms), since the last line; at most
/// [`DELIVERIES`] of them.
static DELIVERED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
const DELIVERIES: usize = 1 << 16;

fn note_delivery(took: std::time::Duration) {
    let mut all = DELIVERED.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() < DELIVERIES {
        all.push(took.as_millis().min(u128::from(u32::MAX)) as u32);
    }
}

/// Median, 95th percentile and most of `all`, and how many; sorts it.
fn spread(all: &mut [u32]) -> [u32; 4] {
    all.sort_unstable();
    let at = |q: usize| all.get((all.len() * q / 100).min(all.len().saturating_sub(1))).copied().unwrap_or(0);
    [at(50), at(95), all.last().copied().unwrap_or(0), all.len() as u32]
}

/// With the frame summary, with the switch on or `VICTORY_METAL_DELIVERY_LOG=1`:
/// how much of the textures' new bytes went by handles and how much from
/// title memory, there as uploaded and as it would be without
/// `VICTORY_METAL_TEX_MIP_DROP` (the share is of that); what the latter hold
/// now, both ways; and how long the handles' changes took.
pub(crate) fn cover_log() {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| crate::mips::on() || crate::switch::on("VICTORY_METAL_DELIVERY_LOG")) {
        return;
    }
    static SEEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let since = |k: usize, now: u64| now - SEEN[k].swap(now, Relaxed);
    let (handles, bytes) = (since(0, MADE.load(Relaxed)), since(1, UPLOADED.load(Relaxed)));
    let previews = PREVIEWS.swap(0, Relaxed);
    let finer = FINER_PREVIEWS.swap(0, Relaxed);
    let checked = FINER_CHECKS.swap(0, Relaxed);
    if checked != 0 || finer != 0 {
        tracing::info!(finer, checked, "mips: finer resident views used over coarse stand-ins");
    }
    if previews > 0 {
        tracing::info!(previews, "mips: resident views used before first exchange");
    }
    let [old, old_bytes, old_full] = super::texture::take_first_uploads();
    let [held, held_bytes, held_full] = super::texture::from_memory();
    let mib = |n: u64| n as f64 / (1 << 20) as f64;
    let share = 100.0 * bytes as f64 / ((bytes + old_full) as f64).max(1.0);
    let [half, p95, most, n] = spread(&mut std::mem::take(&mut *DELIVERED.lock().unwrap_or_else(|e| e.into_inner())));
    tracing::info!(
        "mips cover: handles {:.1} MiB uploaded, {handles} textures made, old path {:.1} MiB/{old} uploaded, {:.1} MiB with every level; handles' share {share:.0} %; \
         old path holds {held} textures, {:.0} MiB, {:.0} MiB with every level; handles hold {:.0} MiB; delivery of {n} changes \
         (asked for to shown) median {half} ms, p95 {p95} ms, most {most} ms",
        mib(bytes),
        mib(old_bytes),
        mib(old_full),
        mib(held_bytes),
        mib(held_full),
        mib(MADE_BYTES.load(Relaxed).saturating_sub(GONE_BYTES.load(Relaxed))),
    );
}

/// The bytes uploaded into the handles' textures since the start.
#[cfg(test)]
pub(crate) fn uploaded() -> u64 {
    UPLOADED.load(Relaxed)
}

/// The handles' textures that stand now.
#[cfg(test)]
pub(crate) fn standing() -> u64 {
    MADE.load(Relaxed) - GONE.load(Relaxed)
}

/// For the line: the handles' textures made and gone since the start.
pub(crate) fn figures() -> String {
    let (made, gone) = (MADE.load(Relaxed), GONE.load(Relaxed));
    let (made_bytes, gone_bytes) = (MADE_BYTES.load(Relaxed), GONE_BYTES.load(Relaxed));
    format!(
        "the handles' textures since the start: {made} made, {gone} gone, {} standing with {:.1} MiB; Metal made none for {}",
        made.saturating_sub(gone),
        made_bytes.saturating_sub(gone_bytes) as f64 / (1 << 20) as f64,
        NOT_MADE.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recorded_compatible_read_only_supersets_replace_a_coarse_stand_in() {
        let make = |first| Hosted {
            #[cfg(windows)]
            lost_copy: std::sync::atomic::AtomicBool::new(false),
            key: [0; 14],
            first,
            mips: 10,
            slices: 1,
            width: 512,
            height: 512,
            depth: 1,
            bytes: 0,
            recorded: std::sync::atomic::AtomicBool::new(false),
            #[cfg(windows)]
            texture: OnceLock::new(),
            #[cfg(windows)]
            making: Mutex::new(()),
        };
        let tail = make(4);
        let mut exact = make(0);
        assert!(!finer_preview(true, &exact, &tail));
        exact.recorded.store(true, std::sync::atomic::Ordering::Release);
        assert!(finer_preview(true, &exact, &tail));
        assert!(!finer_preview(false, &exact, &tail));
        assert!(!finer_preview(true, &exact, &exact));
        assert!(!finer_preview(true, &exact, &make(10)));
        exact.first = 6;
        assert!(!finer_preview(true, &exact, &tail));
        exact.first = 1;
        exact.slices = 2;
        assert!(!finer_preview(true, &exact, &tail));
        exact.slices = 1;
        exact.mips = 9;
        assert!(!finer_preview(true, &exact, &tail));
        exact.mips = 10;
        exact.width = 256;
        assert!(!finer_preview(true, &exact, &tail));
        exact.width = 512;
        exact.key[3] = 1;
        assert!(!finer_preview(true, &exact, &tail));
    }

    #[test]
    fn exact_preview_requires_the_entire_requested_2d_srv() {
        let key = [3, 0, 0, 0, 256, 0, 256, 1 | 9 << 16, 71, 1, 0, 0, 0, 0];
        let shape = handle_shape(&key, 1).unwrap();
        let h = Hosted::for_handle(&shape).unwrap();
        let srv = [71, 4, 0x1688, 0, 1, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut e = Entry { ident: 7, ..Entry::default() };
        assert!(!exact_srv(&e, &h, &key, &srv), "a neighbouring store hit is insufficient");
        e.exact = true;
        assert!(exact_srv(&e, &h, &key, &srv));
        let mut full = srv;
        full[4] = 0;
        assert!(!exact_srv(&e, &h, &key, &full), "original end falls short of the last resident level");
        for count in [0, 9, 15, u32::MAX] {
            full[5] = count;
            assert!(exact_srv(&e, &h, &key, &full));
        }
        for (word, value) in [(1, 5), (2, 0x1924), (4, u32::MAX), (4, 2), (5, 7), (6, 1), (7, 1.0f32.to_bits())] {
            let mut bad = srv;
            bad[word] = value;
            assert!(!exact_srv(&e, &h, &key, &bad));
        }
        let mut other = key;
        other[8] = 77;
        assert!(!exact_srv(&e, &h, &other, &srv));
        e.ident = 0;
        assert!(!exact_srv(&e, &h, &key, &srv));
        e.ident = 7;
        e.shown = Some(h.clone());
        assert!(!exact_srv(&e, &h, &key, &srv));
    }

    /// mac: the handle a texture's ident names is forgotten with it, and only by it.
    #[test]
    fn a_released_handle_leaves_the_ident_map_only_for_itself() {
        let (a, b, ident) = (0x7_1000_0001_u64, 0x7_1000_0002_u64, 0x8000_00ab_0000_0003_u64);
        handle_made(a, ident, None);
        handle_made(b, ident, None);
        with_by_ident(|m| m.insert(ident, b));
        handle_released(a);
        assert_eq!(with_by_ident(|m| m.get(&ident).copied()), Some(b), "another handle's release leaves it");
        handle_released(b);
        assert_eq!(with_by_ident(|m| m.get(&ident).copied()), None, "its own release forgets it");
        assert!(with_registry(|r| !r.contains_key(&b)));
        #[cfg(windows)]
        {
            let (shown, id, stood) = shown_and_ident(b, true, None);
            assert!(shown.is_none() && id == 0 && !stood, "a released handle shows nothing");
        }
    }

    /// A slot the title wrote again while an exchange found its old record
    /// gone is still the handle's; one not written again is forgotten.
    #[cfg(windows)]
    #[test]
    fn a_slot_noted_again_meanwhile_is_not_forgotten() {
        let handle = 0x7_1000_0003_u64;
        handle_made(handle, 0, None);
        let (resource, desc) = ([0u32; 14], [0u32; 16]);
        slot_made(handle, 1, 5, 11, false, &resource, &desc);
        slot_made(handle, 1, 6, 12, false, &resource, &desc);
        let collected = [((1usize, 5u32), 11u64), ((1, 6), 12)];
        slot_made(handle, 1, 5, 13, false, &resource, &desc);
        forget_slots(handle, &collected);
        let left = with_registry(|r| r[&handle].slots.iter().map(|(&at, slot)| (at, slot.key)).collect::<Vec<_>>());
        assert_eq!(left, [((1, 5), 13)]);
        handle_released(handle);
    }

    #[test]
    fn the_spread_is_of_what_there_is() {
        assert_eq!(spread(&mut []), [0; 4]);
        assert_eq!(spread(&mut [7]), [7, 7, 7, 1]);
        let mut all: Vec<u32> = (1..=100).rev().collect();
        assert_eq!(spread(&mut all), [51, 96, 100, 100]);
    }

    /// mac: how long handles stayed null, by bucket.
    #[test]
    fn null_waits_are_bucketed_by_frames() {
        let _ = take_null_waits();
        for frames in [0, 1, 2, 3, 4, 15, 16, 900] {
            note_null_wait(frames);
        }
        let w = take_null_waits();
        // Other tests may add to the counts meanwhile: at least these.
        assert!(w[0] >= 1 && w[1] >= 1 && w[2] >= 2 && w[3] >= 2 && w[4] >= 2, "{w:?}");
    }
}
