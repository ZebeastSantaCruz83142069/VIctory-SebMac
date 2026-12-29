//! Settings of the Mac line (`emit::Options`), all off by default, in a
//! struct and a file of their own so that a new one needs no new field in
//! the test initialisers and little of `lower.rs`.
//!
//! Early depth-stencil ([`Mac::early_depth`], `emit::Options::early_depth`):
//! a pixel program whose `DB_SHADER_CONTROL` has `DEPTH_BEFORE_SHADER` (bit
//! 12) set gets DXIL's `ForceEarlyDepthStencil` shader flag (bit 3, HLSL's
//! `[earlydepthstencil]`). Both say the same thing: the depth and stencil
//! tests *and their writes* are done before the program runs, a fragment
//! that fails them never runs it (so it writes no image and no colour), and
//! a discard only takes back the colour outputs and the image writes after
//! it, not the depth write. The console's compiler sets the bit for exactly
//! that attribute; Mesa's AMD drivers set it for the same meaning (GL's
//! `early_fragment_tests`), together with `EXEC_ON_NOOP` (bit 10) when the
//! program writes memory and `KILL_ENABLE` (bit 6) when it discards. Grand
//! Theft Auto VI's see-through passes carry it (0x1450 = bits 4, 6, 10, 12
//! in the alpha pre-pass; `notes/hair.md`). Without the flag D3D12 runs a
//! program that writes images or discards before the depth test, so
//! fragments hidden behind opaque geometry record into the pre-pass images.
//!
//! The rule is narrower than "bit 12 set" where the two definitions could
//! differ or the host could refuse the program ([`early_depth`]):
//!
//! * not when the register lets the program export depth, a stencil value
//!   or a coverage mask (bits 0, 1, 2 and 8), nor when the translated
//!   program has such an output (`SV_Depth*`, `SV_StencilRef`,
//!   `SV_Coverage`): with the flag D3D ignores a depth output, and Metal
//!   refuses a function with early tests that returns depth or stencil;
//! * not when the program reads the coverage mask (`SPI_PS_INPUT_ADDR` bit
//!   14): under the flag D3D hands it the coverage left after the depth
//!   test, the console the rasterizer's unless another bit asks for that.
//!
//! No program of the title with bit 12 is in either group (3,023 pixel
//! programs counted, `notes/hair.md`), so there the rule is "bit 12". A
//! discard needs no exclusion: both definitions keep the early depth write
//! of a discarded fragment.
//!
//! Lock writers ([`Mac::lock_helpers`], [`Mac::lock_keys`];
//! `emit::Options::atomic_lock_helpers` and `atomic_lock_keys`): with
//! [`Parts::atomic_locks`] a 64-bit image atomic is a loop over the wave's
//! lanes in which each lane in its turn takes a lock word by a 32-bit
//! compare-exchange, spinning up to 65,536 tries, then loads the texel,
//! stores the result and frees the lock ([`Lower::locked_atomic64`]). With
//! these settings only the lanes that can change the texel enter that loop
//! ([`Lower::atomic64_of_writers`]); what they do in it is unchanged.
//!
//! Why not without a lock: the texel is one R32G32_UINT texel, and D3D12
//! has no atomic on one channel of a two-channel texel (its 32-bit image
//! atomics take a whole texel of a one-channel 32-bit format; the lock
//! loop's own 32-bit atomics are on the raw lock-word buffer). Whole-texel
//! loads and stores alone cannot keep a maximum: two lanes load, the larger
//! stores first, the smaller stores last. So the lock stays, and with it
//! the guarantee the title needs: when all writers of a pass have finished,
//! the texel holds the maximum of its start and of every value written,
//! both halves from the same value.
//!
//! * Helper lanes (`lock_helpers`, pixel programs). A pixel lane that the
//!   primitive does not cover, or that was discarded, runs on for its
//!   quad's derivatives and the host drops what it writes
//!   (`structure`, module notes: "helper lanes of a pixel shader count as
//!   live"). In the lock loop that is a lane whose lock exchange is
//!   dropped and returns whatever the host leaves there: where that is not
//!   "the lock was free", the lane spins its 65,536 tries while its whole
//!   wave waits, as helper lanes did in waterfall loops
//!   ([`Lower::helper_reads_own`]). Its load, store and unlock are dropped
//!   too, so leaving the loop out for it changes no memory. It is told by
//!   DXIL's `IsHelperLane`, which pixel programs already use; a lane the
//!   host does not report as one goes through the loop as before.
//! * Keys below the texel's (`lock_keys`, `umax` whose old value the
//!   program does not read: all but one of the title's 954). A lane first
//!   loads the texel without the lock and stays out when the texel's high
//!   dword is above its value's. Why that is exact:
//!   1. Every store to the texel is the lock loop's, made with the lock
//!      held, of `max(texel, value)` as a whole. So the texel never falls
//!      while unsigned maxima are its only writers, nor does its high
//!      dword, and it is always its start or one writer's whole value: no
//!      two writers' halves are ever stitched together.
//!   2. A load without the lock may fall between the two halves of a
//!      store. Its high dword alone is still a high dword the texel had or
//!      is getting: one 32-bit channel is read in one piece.
//!   3. A lane that stays out saw a high dword above its own. By 1 the
//!      texel's high dword ends at least there, so the texel ends above
//!      the lane's value: the value is not the maximum and is not missed.
//!   4. Every other lane runs the lock loop as before.
//!   The low dword is not compared: by 2 it may belong to an older value
//!   than the high dword read with it. Equal high dwords take the lock.
//!   (In the title the high dword looks like the fragment's depth and the
//!   low one like two packed 16-bit values, `notes/hair.md`.) Other writers than
//!   maxima on the same image in the same pass would void 1; the title's
//!   64-bit atomics are all `umax`, and no program with one stores to an
//!   image.
//!
//! Descriptor dwords read as data ([`Mac::descriptor_as_data`],
//! `emit::Options::descriptor_as_data`; from ScarlettMac 4921b7e6): a
//! program that reads a descriptor's dwords as numbers, never as a resource,
//! had its translation stopped where the descriptor's source could not
//! answer a dword ([`Lower::view_addresses`]' dwords of a slot,
//! [`Lower::descriptor_data`]). With this setting the two ends that can
//! answer them do:
//!
//! * a buffer's dword 2, its record count (bytes for a raw view), is filled
//!   into the host's view-address table by the host itself, from the view
//!   the slot holds (`descriptor/host.rs`, `address_words`), and the program
//!   reads it from the same table as dwords 0-1;
//! * a scalar load through a root descriptor's address reads the resource
//!   itself, the memory the load names (`emit`, "Root parameters past the
//!   user SGPRs": a root descriptor is a title address), through the title
//!   memory page table, as a scalar load from memory is; the program's
//!   root views are then title memory too (`root_memory`).
//!
//! What stays refused is what the host cannot answer from the view: a
//! buffer's dword 3 (its console format words) and an image's dwords 4-7
//! (its depth, base level and sample count), so a program that reads one is
//! still stopped instead of computing with a made-up value.
//!
//! The register's bit names are AMD's (as in Mesa's `sid.h`), written from
//! memory: the tree has no table of them.

use super::*;

/// What the Mac line's switches ask of a translation; all off (the
/// default): the translation is what it was without them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mac {
    /// Pixel programs that ask for the depth test before the shader get
    /// the early depth-stencil flag (`emit::Options::early_depth`; the
    /// module notes).
    pub early_depth: bool,
    /// Under atomic locks, helper lanes of a pixel program stay out of the
    /// lock loop (`emit::Options::atomic_lock_helpers`; the module notes,
    /// "Lock writers").
    pub lock_helpers: bool,
    /// Under atomic locks, a lane whose `umax` value has a high dword below
    /// the texel's stays out of the lock loop
    /// (`emit::Options::atomic_lock_keys`).
    pub lock_keys: bool,
    /// LDS that a group of one console wave shares gets the finer order of
    /// [`super::lds_order`] where [`split_wave_barriers`] finds none
    /// (`emit::Options::lds_order`).
    pub lds_order: bool,
    /// LDS that a group of one console wave shares across the rounds of a
    /// loop, with lanes that leave the program on the way, gets group
    /// barriers where every thread that has not ended meets
    /// ([`super::lds_rounds`], `emit::Options::lds_rounds`).
    pub lds_rounds: bool,
    /// With [`Mac::walk`]: a first-lane read under a narrowed EXEC is handed
    /// over across the halves (the console's EXEC as a ballot, then its
    /// first lane's value), also in a block the group runs together
    /// ([`super::exchange`], `emit::Options::halves_whole_wave`; the walk's
    /// part is `emit::walk`).
    pub whole_wave: bool,
    /// With [`Mac::whole_wave`]: not its LDS part
    /// (`emit::Options::halves_whole_wave_no_lds`).
    pub whole_wave_no_lds: bool,
    /// In halves, a read across them in a block every lane runs once is
    /// handed over through group-shared memory, exact across the halves
    /// ([`super::exchange`], `emit::Options::halves_exchange`). Also: a
    /// lane mask held as a number whose two dwords different instructions
    /// write is tested by both ([`Lower::pair_high`]), not by the low one
    /// alone.
    pub exchange: bool,
    /// A size query on a writable image (`getDimensions`) asks for level 0
    /// instead of an undefined level (`emit::Options::uav_size_level0`).
    /// D3DMetal answers the undefined one with 0 x 0 and level 0 with the
    /// size of the view's level (measured, `uav_size_tests`). The console
    /// compiler's code adds 1 to the descriptor's "size - 1" fields, so a
    /// size of 0 reads as 65,536 x 65,536: the title's 35 programs that
    /// compute with such a size divide by it or test coordinates against
    /// it (`notes/uav-size.md`; first seen in its shadow min/max program,
    /// `07f451a14b13fecb`).
    pub uav_level0: bool,
    /// `emit::Options::min_gather_samples`.
    pub min_gather: bool,
    /// Level-0 samples of the 2D array dimension read a cube array
    /// ([`super::cube_array`], `emit::Options::cube_arrays`).
    pub cube_arrays: bool,
    /// Use four offset gathers for the title's first depth reduction only.
    pub hiz_guard: bool,
    /// Percentage subtracted from reversed Z in the occlusion pyramid only.
    pub hiz_margin: u8,
    /// Apply the per-draw 2x2 coverage mask before writing color or depth.
    pub lod_mask: bool,
    /// The water resolve's fallback searches test the ray ID
    /// (`emit::Options::water_fix`).
    pub water_fix: bool,
    /// A bit set in one step in an unordered 2D picture of 8 bits a texel
    /// lands in that texel ([`Lower::byte_or`], `emit::Options::narrow_or`).
    pub narrow_or: bool,
    /// Typed accesses add the view's gap to their element index
    /// (`emit::Options::typed_gap`).
    pub typed_gap: bool,
    /// Typed loads of 32 bits a channel go through the integer handle alone
    /// (`emit::Options::typed_integer`).
    pub typed_integer: bool,
    /// With [`Mac::exchange`]: a half's answer is also handed over in a
    /// block that a thread group runs together, under branches every
    /// thread of the group takes the same way ([`super::together`]). Set
    /// for the programs `emit::walk` opens to every lane
    /// (`emit::Options::halves_walk`).
    pub walk: bool,
    /// In halves with half-local reads ([`HalvesLocal`]), a read across
    /// the halves that [`Mac::exchange`] does not hand over is handed over
    /// the Mac port's way where every lane of the group runs the block
    /// together ([`Lower::across_first`], `emit::Options::halves_across`),
    /// and only elsewhere answered from the reader's own half. Without
    /// half-local reads that hand-over is made whatever this says.
    pub across: bool,
    /// The dwords of one console load are read four a call where the
    /// four's offset is a constant below 2^32 (`Lower::raw_dwords`,
    /// `emit::Options::wide_loads`). The console reads each dword past a
    /// view's end as zero and keeps those before; D3DMetal answers a
    /// four-dword call reaching past the end the same way, dword by dword
    /// (64bitMango 759c4d6b measured it, and Metal's bounds-checked pool
    /// views). Table and heap views on Metal are not measured.
    pub wide_loads: bool,
    /// 16-bit float results through the host's conversion, and the fused
    /// `v_fma_f16` as an f32 multiply-add ([`super::host16`],
    /// `emit::Options::f16_host`; from notmytempo): the exact forms' results
    /// where the host rounds to nearest even and keeps f16 denormals, but
    /// for a fused multiply-add whose f32 sum lands on an f16 midpoint.
    pub f16_host: bool,
    /// Native binary16 arithmetic ([`super::native16`],
    /// `emit::Options::native_f16`).
    pub native_f16: bool,
    /// Shorter exact f16 roundings ([`super::f16_lean`],
    /// `emit::Options::f16_lean`).
    pub f16_lean: bool,
    /// A built-in fractional constant of a 16-bit source read as the 16-bit
    /// number (`emit::Options::f16_const`): `v_pack_b32_f16`'s sources and
    /// the half sources of `v_fma_mix_f32`, `v_fma_mixlo_f16` and
    /// `v_fma_mixhi_f16`. Without it the 32-bit constant, as before.
    pub f16_const: bool,
    /// A first-lane read under a narrowed EXEC reads the first lane still on
    /// ([`super::first_active`], `emit::Options::first_active`).
    pub first_active: bool,
    /// Quad permutations that are a swap, a broadcast or the identity as
    /// one quad operation or none ([`super::quad_swap`],
    /// `emit::Options::quad_swap`; from notmytempo). Exact.
    pub quad_swap: bool,
    /// Every BVH node test misses without reading the node
    /// (`lower::bvh`, `emit::Options::bvh_miss`): a box node gives no
    /// child, a triangle node the triangle miss. For a title whose
    /// structures are never built here (the builder held back): its walks
    /// then end at the root instead of in whatever lies in that memory.
    pub bvh_miss: bool,
    /// A descriptor's dwords that the program only reads as numbers come
    /// from the descriptor's own source rather than stopping the program
    /// (`emit::Options::descriptor_as_data`, [`Lower::view_addresses`],
    /// [`Lower::memory_smem`]; the module notes, "Descriptor dwords read as
    /// data").
    pub descriptor_as_data: bool,
    /// A vector buffer load through a descriptor the program builds around
    /// its constant table reads the table (`lower::code_table`,
    /// `emit::Options::code_table_loads`), instead of a missing value.
    pub code_table_loads: bool,
    /// A read of title memory of more than a dword whose bytes reach the
    /// next 64 KiB page looks that page up too and reads its dwords there
    /// through that page's copy (`lower::pages`,
    /// `emit::Options::cross_page_reads`; VIctory-macOS #595).
    pub cross_page_reads: bool,
    /// A read of title memory sets no bit in the page table's bitmap and a
    /// write only its written pages' (`emit::Options::memory_quiet`): no
    /// marks for missed pages, which nothing reads on Metal
    /// (`victory-gpu`'s `metal::pages::drain_bitmap` walks written pages).
    pub memory_quiet: bool,
    /// A read of title memory at an address made from the one before it
    /// (`Lower::add64` on the same base) takes that one's page-table entry
    /// where both lie in one 64 KiB page, looking its own up only where
    /// they do not (`emit::Options::memory_reuse`; needs `memory_quiet`).
    pub memory_reuse: bool,
    /// An access of title memory that misses reads and writes the null
    /// pair's views at byte 0 instead of at the address's low dword
    /// (`emit::Options::memory_guard`): for a host that does not check
    /// bounds and keeps memory of its own behind the null pair.
    pub memory_guard: bool,
    /// The dword at this byte of a table's constant buffer, loaded at a
    /// constant offset, is the host's frame time ([`Lower::frame_seconds`],
    /// `emit::Options::frame_seconds_at`).
    pub frame_seconds_at: Option<u32>,
    /// In halves, three inputs that differ between lanes are not taken as
    /// one value per console wave ([`super::halves::lane_uniform`],
    /// `emit::Options::halves_uniform_strict`; from trustno1 #2389).
    pub uniform_strict: bool,
    /// A wave64 compute program of more than 32 threads that loads a UAV
    /// after a UAV store with no barrier between gets group barriers where
    /// every lane of the group runs together ([`super::uav_order`],
    /// `emit::Options::halves_order`; from trustno1 #2421).
    pub halves_order: bool,
    /// Where the halves of a console wave meet, they fence buffers too, and
    /// they meet before some of the lanes go on alone to write group memory
    /// ([`super::barriers::before_lone_writes`],
    /// `emit::Options::fenced_counts`; after larp-macos).
    pub fenced_counts: bool,
    /// The marks of a block's reads of missing pages at its end, behind one
    /// branch (`emit::Options::memory_marks_once`).
    pub memory_marks_once: bool,
    /// Exact shortcuts in the float lowering where an operand is known: a
    /// minimum or maximum without the signed-zero fix-up (and the flush)
    /// that cannot change it, a legacy multiply without the zero tests
    /// ([`super::fast_math`], `emit::Options::fast_math`; after
    /// notmytempo's `FAST_MATH`).
    pub fast_math: bool,
    /// With [`Mac::whole_wave`]: a first-lane read under a narrowed EXEC
    /// is handed over at one barrier, each half's ballot and its own first
    /// lane's value together, instead of the ballot and then the lane
    /// ([`Lower::exchanged_first`], `emit::Options::halves_fast_first`;
    /// after notmytempo's `FAST_EXCHANGE`).
    pub fast_first: bool,
    /// The flush of a value that is no denormal is left out: a minimum,
    /// maximum or median, a value after the output modifier, a flushed
    /// value clamped, a converted integer, a constant ([`super::fast_math`],
    /// "Values known flushed"; `emit::Options::fast_flush`).
    pub fast_flush: bool,
    /// A run of indirect draws runs as one (`emit::Options::merged_draws`).
    pub merged_draws: bool,
    /// A mesh program as a compute program writing a scratch ring
    /// (`emit::Options::mesh_pull`).
    pub mesh_pull: bool,
    /// And one with clip distances too (`emit::Options::mesh_pull_clip`).
    pub mesh_pull_clip: bool,
    /// And one that runs once for a run of draws (`emit::Options::mesh_pull_merged`).
    pub mesh_pull_merged: bool,
    /// And one that writes each thread's primitive once where it can
    /// (`emit::Options::mesh_pull_once`).
    pub mesh_pull_once: bool,
    /// And the channels of a vertex it writes, if not all (`emit::Options::pull_keep`).
    pub pull_keep: Option<crate::emit::PullKeep>,
    /// A store to a heap's buffer view only where it lies inside it
    /// (`emit::Options::store_guard`).
    pub store_guard: bool,
    /// A legacy multiply is the plain product (`emit::Options::plain_legacy_mul`,
    /// a measurement: not exact for zero times infinity or NaN).
    pub plain_legacy_mul: bool,
    /// And 0 all the same beside an infinity the program made
    /// (`emit::Options::legacy_zero`, [`super::legacy_zero`]).
    pub legacy_zero: bool,
    /// Constants of a table or the heap at a fixed offset are read as a
    /// constant buffer's (`Lower::constant_rows`,
    /// `emit::Options::native_constants`).
    pub native_constants: bool,
    /// Normalized codes by two products (`emit::Options::norm_products`).
    pub norm_products: bool,
    /// A legacy multiply's zero tests as `min(|a|, |b|) < 2^-126`
    /// (`emit::Options::min_legacy_mul`; exact).
    pub min_legacy_mul: bool,
    /// Console float rules left out (`emit::Options::plain_float`, a
    /// measurement): 1 denormal flushes, 2 min/max signed-zero fix-ups,
    /// 4 sine/cosine turn reduction.
    pub plain_float: u8,
    /// With [`Parts::view_marks`](super::Parts): image reads of texture
    /// views taken from the heap set no read marks
    /// (`emit::Options::no_read_marks`; the module notes, "Read marks").
    pub no_read_marks: bool,
    /// With [`Parts::view_marks`](super::Parts): stores and atomics through
    /// heap buffer views set no write marks
    /// (`emit::Options::no_write_marks`; the module notes, "Write marks").
    pub no_write_marks: bool,
    /// Read marks whose heap index is made of user data and constants are
    /// left to the host (`emit::Options::host_read_marks`,
    /// [`Lower::mark_view_read`](super::Lower)).
    pub host_read_marks: bool,
    /// With [`Mac::host_read_marks`]: those are set in the shader too, from
    /// `VIEW_READS_VERIFY` (`emit::Options::read_marks_verify`).
    pub read_marks_verify: bool,
    /// The host reads 32-bit denormals as zeros in compares, minimums,
    /// maximums and arithmetic, and its arithmetic gives none (Apple GPUs):
    /// the flush is a compare with zero, a minimum or maximum flushes its
    /// result once instead of both operands, and sums and products are not
    /// flushed again ([`super::fast_math`], "A host that reads denormals as
    /// zeros"; `emit::Options::host_daz`; from macbox-gdk 97e8ef7). Exact
    /// only on such a host.
    pub host_daz: bool,
    /// With [`Mac::host_daz`]: a minimum, maximum or median whose result
    /// only float arithmetic and float compares read is the host's own
    /// operation ([`super::float_readers`], `emit::Options::fast_minmax`;
    /// from macbox-gdk a7b3583). Not exact: a zero's sign, and a median with
    /// a NaN among its operands.
    pub fast_minmax: bool,
    /// A gather at a level reads inside it alone (`emit::Options::gather_clamp`).
    pub gather_clamp: bool,
    /// With it: a median of a NaN and a zero's sign before a reciprocal are
    /// the console's (`emit::Options::med3_nan`).
    pub med3_nan: bool,
    /// `v_rcp_f32` and `v_rcp_iflag_f32` divide with `arcp`
    /// (`emit::Options::rcp_fast`).
    pub rcp_fast: bool,
    /// `v_cmp_class` of a constant mask that asks for one run of the numbers'
    /// sizes is one integer compare of the bits ([`super::class_bits`],
    /// `emit::Options::class_bits`). Exact.
    pub class_bits: bool,
    /// With [`Mac::f16_host`]: an f16 result rounded to nearest even is a
    /// native narrowing ([`super::host16`], `emit::Options::f16_nearest`).
    pub f16_nearest: bool,
    /// With [`Mac::f16_nearest`]: a finite number too large for an f16 becomes
    /// an infinity, not 65,504 (`emit::Options::f16_unbounded`).
    pub f16_unbounded: bool,
    /// The program's own f32 sums and products may be fused by the host
    /// (`emit::Options::contract`).
    pub contract: bool,
    /// And may give a zero of the other sign (`emit::Options::loose`).
    pub loose: bool,
    /// Or be joined and replaced by near ones, or more
    /// (`emit::Options::fast_floats`).
    pub fast_floats: crate::emit::FastFloats,
    /// A lockstep branch in a block that is on no cycle hands its decision
    /// over through slots of its own, stored once, and so needs no barrier
    /// after its loads ([`Lower::lockstep_stay`],
    /// `emit::Options::halves_site_slots`; from macbox-gdk a7b3583). Exact.
    pub site_slots: bool,
}

thread_local! {
    /// Size queries on writable images in the translations this thread
    /// made since [`take_uav_size_queries`]: from a descriptor's dwords,
    /// by `image_get_resinfo`.
    static UAV_SIZE_QUERIES: std::cell::Cell<[u32; 2]> = const { std::cell::Cell::new([0; 2]) };
}

/// Counts a size query on a writable image whose answer the program
/// uses, whatever [`Mac::uav_level0`] says (for `translate --list`, which
/// names the title's programs that have one; `notes/uav-size.md`).
impl Mac {
    /// With [`Mac::descriptor_as_data`]: whether root parameter `param` is a
    /// root descriptor, whose address a scalar load reads as the resource's
    /// own memory (the module notes, "Descriptor dwords read as data"); the
    /// program's root views are then title memory (`root_memory`).
    pub(super) fn root_as_memory(&self, layout: &[crate::native::RootParam], param: usize) -> bool {
        self.descriptor_as_data && matches!(layout.get(param).map(|p| p.root), Some(RootType::Descriptor))
    }

    /// How many leading dwords of a buffer descriptor the host's view
    /// addresses answer ([`Lower::view_addresses`]): the address (0-1), and
    /// with [`Mac::descriptor_as_data`] the record count (2), which the host
    /// fills in too (`descriptor/host.rs`, `address_words`).
    pub(super) fn buffer_words(&self) -> u32 {
        if self.descriptor_as_data { 3 } else { 2 }
    }
}

pub(super) fn note_uav_size_query(resinfo: bool) {
    UAV_SIZE_QUERIES.with(|q| {
        let mut n = q.get();
        n[usize::from(resinfo)] += 1;
        q.set(n);
    });
}

/// Whether `p` reads one of `values` as a number: in an instruction that
/// does not take it as part of a descriptor (an image's or a buffer's
/// resource, a sampler, the base of a scalar buffer load), directly or
/// through phis. A descriptor's dwords are loaded together; only a program
/// that computes with the size dwords asks for the size.
pub(super) fn read_as_numbers(p: &Program, values: &[Value]) -> bool {
    let mut set: HashSet<Value> = values.iter().copied().collect();
    loop {
        let before = set.len();
        for phi in p.blocks.iter().flat_map(|b| &b.phis) {
            if phi.args.iter().any(|a| set.contains(a)) {
                set.insert(phi.value);
            }
        }
        if set.len() == before {
            break;
        }
    }
    let within = |o: &Operand, reg: Reg| match (*o, reg) {
        (Operand::Scalar { code, dwords }, Reg::S(r)) => (code..code + dwords).contains(&r),
        _ => false,
    };
    p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
        i.reads.iter().any(|&(reg, v)| {
            set.contains(&v)
                && !match &i.fields {
                    Fields::Image { rsrc, sampler, .. } => {
                        within(rsrc, reg) || sampler.as_ref().is_some_and(|s| within(s, reg))
                    }
                    Fields::Buffer { rsrc, .. } => within(rsrc, reg),
                    Fields::Smem { base, .. } => within(base, reg),
                    _ => false,
                }
        })
    })
}

/// The counts since the last call, and zeroes them: queries from a
/// descriptor's dwords, queries by `image_get_resinfo`.
pub(crate) fn take_uav_size_queries() -> [u32; 2] {
    UAV_SIZE_QUERIES.with(|q| q.replace([0; 2]))
}

/// `DB_SHADER_CONTROL`: the program exports depth (`Z_EXPORT_ENABLE`).
const Z_EXPORT: u32 = 1 << 0;
/// The program exports a stencil test value or a stencil operation value.
const STENCIL_EXPORTS: u32 = 1 << 1 | 1 << 2;
/// The program exports a coverage mask (`MASK_EXPORT_ENABLE`).
const MASK_EXPORT: u32 = 1 << 8;
/// `DEPTH_BEFORE_SHADER`: depth and stencil are tested and written before
/// the program runs.
const DEPTH_BEFORE_SHADER: u32 = 1 << 12;
/// `SPI_PS_INPUT_ADDR`: the program reads the coverage mask
/// (`io::Input::SampleCoverage`).
const COVERAGE_INPUT: u32 = 1 << 14;

/// Whether a pixel program with these registers and translated outputs is
/// one whose early depth test D3D's flag states exactly (the module notes).
pub(crate) fn early_depth(db_shader_control: u32, input_addr: u32, outputs: &[SigElement]) -> bool {
    db_shader_control & DEPTH_BEFORE_SHADER != 0
        && db_shader_control & (Z_EXPORT | STENCIL_EXPORTS | MASK_EXPORT) == 0
        && input_addr & COVERAGE_INPUT == 0
        // SV_Coverage, SV_Depth and its two bounded forms, SV_StencilRef.
        && !outputs.iter().any(|o| matches!(o.kind, 14 | 17..=20))
}

impl Lower<'_> {
    /// Sets the early depth-stencil flag where [`Mac::early_depth`] is on
    /// and [`early_depth`] holds for the program.
    pub(super) fn early_depth_flag(&mut self) {
        if let StageIo::Ps {
            db_shader_control,
            input_addr,
            ..
        } = self.x.native.io
            && self.x.mac.early_depth
            && !self.x.mac.lod_mask
            && self.s.pixel
            && early_depth(db_shader_control, input_addr, &self.s.outputs)
            // A discard that stands in for the clipper must come before
            // the depth write (`Lower::soft_clip`).
            && !self.s.inputs.iter().any(|e| e.kind == 0 && e.name == super::mesh::CLIP_NAME)
        {
            self.s.flags |= flags::EARLY_DEPTH_STENCIL;
        }
    }
}

/// The sides of the squares a picture of 8 bits a texel and one of 32 are
/// stored in on an Apple GPU, as powers of two (16 KiB either way).
const BYTE_TILE: u32 = 7;
const DWORD_TILE: u32 = 6;

impl Lower<'_> {
    /// Where, and with what value, a 32-bit `or` sets `value` in texel (x, y)
    /// of the unordered 2D picture at heap index `index`
    /// ([`Mac::narrow_or`]): the place and the value given, unless the picture
    /// has fewer than 32 bits a texel ([`NARROW_PICTURE`]).
    ///
    /// The title marks where hair, leaves and glass are in a picture of 8 bits
    /// a texel with `image_atomic_or`. An Apple GPU does every such operation
    /// on 32 bits and finds the texel as in a picture of 32 bits a texel: a
    /// quarter of the marks landed in the picture, all but a few of them in the
    /// wrong texel, and the rest in whatever lay behind it in memory. (Seen as
    /// dark rings on skin: the skin's light table lay there.) Both kinds of
    /// picture are stored in squares of 16 KiB, row by row, each in the order
    /// that interleaves the bits of x and y. So the four texels of a 2x2 block
    /// are one 32-bit word, and that word has a texel of its own in the 32-bit
    /// reading of the same memory: the operation is done there, on the byte of
    /// the texel asked for. (Measured on an M1 Max on 22 December 2026, on 250
    /// sizes. Reading the texel and writing it back does not do: within a
    /// render pass it reads what was there before the pass.)
    pub(super) fn byte_or(&mut self, index: V, x: V, y: V, value: V) -> (V, V, V) {
        let c = self.cur;
        let k = |l: &mut Self, n: u32| l.s.m.i32(n);
        let table = self.s.view_addresses_handle();
        let sixteen = k(self, 16);
        let at = self.s.m.bin(c, Bin::Mul, index, sixteen);
        let mark = self.raw_dword(table, at);
        let (zero, one) = (k(self, 0), k(self, 1));
        let narrow = self.s.m.cmp(c, pred::NE, mark, zero);
        let (size, bits) = (k(self, (1 << NARROW_SIZE_BITS) - 1), k(self, NARROW_SIZE_BITS));
        let w = self.s.m.bin(c, Bin::And, mark, size);
        let h = self.s.m.bin(c, Bin::LShr, mark, bits);
        let h = self.s.m.bin(c, Bin::And, h, size);
        // Outside the picture (all of one without a size): no bit, in the first texel.
        let (in_x, in_y) = (self.s.m.cmp(c, pred::IULT, x, w), self.s.m.cmp(c, pred::IULT, y, h));
        let inside = self.s.m.bin(c, Bin::And, in_x, in_y);
        let [tx, ty, v] = [x, y, value].map(|v| self.s.m.select(c, inside, v, zero));
        // The squares in a row of the picture, in its own reading and in the
        // other one (at least 1: a division by 0 has no value).
        let squares = |l: &mut Self, side: u32| {
            let (more, shift) = (k(l, (1 << side) - 1), k(l, side));
            let n = l.s.m.bin(c, Bin::Add, w, more);
            let n = l.s.m.bin(c, Bin::LShr, n, shift);
            let some = l.s.m.cmp(c, pred::NE, n, zero);
            l.s.m.select(c, some, n, one)
        };
        let (own, other) = (squares(self, BYTE_TILE), squares(self, DWORD_TILE));
        let (tile, side, last) = (k(self, BYTE_TILE), k(self, DWORD_TILE), k(self, (1 << BYTE_TILE) - 1));
        let (across, down) = (self.s.m.bin(c, Bin::LShr, tx, tile), self.s.m.bin(c, Bin::LShr, ty, tile));
        let square = self.s.m.bin(c, Bin::Mul, down, own);
        let square = self.s.m.bin(c, Bin::Add, square, across);
        let row = self.s.m.bin(c, Bin::UDiv, square, other);
        let before = self.s.m.bin(c, Bin::Mul, row, other);
        let column = self.s.m.bin(c, Bin::Sub, square, before);
        let [px, py] = [(column, tx), (row, ty)].map(|(square, t)| {
            let start = self.s.m.bin(c, Bin::Shl, square, side);
            let within = self.s.m.bin(c, Bin::And, t, last);
            let half = self.s.m.bin(c, Bin::LShr, within, one);
            self.s.m.bin(c, Bin::Add, start, half)
        });
        // The byte of the word: 0 and 1 on an even row, 2 and 3 on an odd one.
        let (three, four, low) = (k(self, 3), k(self, 4), k(self, 0xFF));
        let (odd_x, odd_y) = (self.s.m.bin(c, Bin::And, tx, one), self.s.m.bin(c, Bin::And, ty, one));
        let (by_x, by_y) = (self.s.m.bin(c, Bin::Shl, odd_x, three), self.s.m.bin(c, Bin::Shl, odd_y, four));
        let shift = self.s.m.bin(c, Bin::Or, by_x, by_y);
        let v = self.s.m.bin(c, Bin::And, v, low);
        let v = self.s.m.bin(c, Bin::Shl, v, shift);
        (
            self.s.m.select(c, narrow, px, x),
            self.s.m.select(c, narrow, py, y),
            self.s.m.select(c, narrow, v, value),
        )
    }
}

impl Lower<'_> {
    /// [`Lower::locked_atomic64`] for the lanes that can change the texel
    /// ([`Mac::lock_helpers`], [`Mac::lock_keys`]; the module notes, "Lock
    /// writers"); the other lanes go round it. `old_read`: the program
    /// reads the old value. Returns the old value's low and high dwords,
    /// in a lane that stays out the texel's as a plain load gives them
    /// (where `old_read` or the key test loaded them, else zeros no one
    /// reads).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn atomic64_of_writers(
        &mut self,
        h: V,
        cs: &[V],
        coords: usize,
        op: &str,
        value: V,
        compare: Option<V>,
        old_read: bool,
        not_rep: V,
    ) -> (V, V) {
        let helpers = self.x.mac.lock_helpers && self.s.pixel;
        let keys = self.x.mac.lock_keys && op == "umax" && !old_read;
        if !helpers && !keys {
            return self.locked_atomic64(h, cs, coords, op, value, compare, not_rep, None);
        }
        let c = self.cur;
        let i32t = self.s.t.i32;
        let zero = self.s.m.i32(0);
        // The texel as it is now, without the lock.
        let mut seen = (zero, zero);
        if keys || old_read {
            self.s.flags |= flags::TYPED_UAV_LOADS;
            let iu = self.s.m.undef(i32t);
            let mut args = vec![h, iu];
            args.extend(cs);
            args.extend([iu, iu, iu]);
            let r = self.s.op(
                c,
                "textureLoad.i32",
                Attr::ReadOnly,
                self.s.t.res_ret_i32,
                66,
                &args,
            );
            seen = (self.s.m.extract(c, r, 0), self.s.m.extract(c, r, 1));
        }
        // The lanes that stay out.
        let mut out = None;
        if helpers {
            let i1 = self.s.t.i1;
            out = Some(
                self.s
                    .op(c, "isHelperLane.i1", Attr::ReadOnly, i1, 221, &[]),
            );
        }
        let mut recheck = None;
        if keys {
            let k32 = {
                let i64t = self.s.m.int(64);
                self.s.m.int_const(i64t, 32)
            };
            let high = self.s.m.bin(c, Bin::LShr, value, k32);
            let high = self.s.m.cast(c, Cast::Trunc, high, i32t);
            // Hair raster and alpha prepasses can have competing maxima.
            // Only include pixels behind the existing helper exclusion.
            // A strict high-word win is conclusive without holding the lock.
            if self.x.native.stage == HwStage::Cs || helpers {
                recheck = Some(high);
            }
            let above = self.s.m.cmp(c, pred::IUGT, seen.1, high);
            out = Some(match out {
                Some(o) => self.s.m.bin(c, Bin::Or, o, above),
                None => above,
            });
        }
        let t = self.s.m.bool(true);
        let goes = self.s.m.bin(c, Bin::Xor, out.expect("a lane test"), t);
        let at = self.begin_guarded(Some(goes));
        let (lo, hi) = self.locked_atomic64(h, cs, coords, op, value, compare, not_rep, recheck);
        let r = self.end_guarded(at, &[(lo, seen.0), (hi, seen.1)]);
        (r[0], r[1])
    }
}

impl Lower<'_> {
    /// Mac (`emit::Options::frame_seconds_at`, `VICTORY_EXPOSURE_REALTIME`):
    /// after a scalar buffer load from a constant buffer in a descriptor
    /// table at a constant offset, the dword it read at that byte is the
    /// host's frame time instead (user data `USER_FRAME_SECONDS`, past
    /// every dword the console's program has and the dispatch's thread
    /// counts). Other loads, and every load without the setting, are as
    /// they were. The title's auto-exposure blends by
    /// `min(dt * speed, 1)` with `dt` its timer step clamped to 1/15 s; with
    /// our frame time there it adapts at the console's rate in real time.
    pub(super) fn frame_seconds(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        let Some(byte) = self.x.mac.frame_seconds_at else {
            return Ok(());
        };
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            offset,
            soffset,
            ..
        } = inst.fields
        else {
            return Ok(());
        };
        let count = match inst.name().strip_prefix("s_buffer_load_dword") {
            Some("") => 1,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Ok(()),
        };
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            return Ok(());
        }
        let Some(src) = self.descriptors.get(&(site, false)).copied() else {
            return Ok(());
        };
        let constants = matches!(self.used_kind(src),
            Some(u) if u.kind == ResourceType::Cbv && u.root == RootType::Table);
        let base = match src {
            Source::Built { address, .. } if address.dynamic.is_none() => address.offset,
            Source::Built { .. } => return Ok(()),
            _ => 0,
        };
        if !constants {
            return Ok(());
        }
        let start = (offset as u32).wrapping_add(base);
        let Some(k) = byte
            .checked_sub(start)
            .filter(|d| d % 4 == 0 && d / 4 < count)
            .map(|d| d / 4)
        else {
            return Ok(());
        };
        let free = self
            .x
            .native
            .layout
            .iter()
            .map(|rp| u32::from(rp.user_data) + rp.sgprs)
            .max()
            .unwrap_or(0);
        let seconds = self.user_at(UserData {
            index: free + 3,
            slot: 0,
            root: RootType::Other(super::super::USER_FRAME_SECONDS),
            dword: 0,
        });
        self.write(inst, Reg::S(code + k as u8), seconds, None);
        Ok(())
    }
}

impl Lower<'_> {
    /// OMSetSampleMaskX on a single-sampled target. A quad's first pixel
    /// occupies the low 16 bits. Discard before any early depth/stencil
    /// update, otherwise an invisible LOD can occlude its replacement.
    pub(super) fn lod_coverage(&mut self) {
        if !self.s.pixel || !self.x.mac.lod_mask || self.run_of_draws() {
            return;
        }
        let free = self.x.native.layout.iter()
            .map(|rp| u32::from(rp.user_data) + rp.sgprs)
            .max().unwrap_or(0);
        if free > 60 {
            return;
        }
        let pos = match self.s.inputs.iter().position(|e| e.kind == 3) {
            Some(i) => {
                let e = &self.s.inputs[i];
                if e.comp != 9 || e.col != 0 || e.cols < 2 || e.half || e.row.is_none() {
                    return;
                }
                i
            }
            None => {
                let row = self.s.inputs.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1);
                if row >= 32 {
                    return;
                }
                self.s.inputs.push(SigElement {
                    name: "SV_Position".into(), index: 0, kind: 3, comp: 9, interp: 4,
                    row: Some(row), col: 0, cols: 4, usage: 0, half: false,
                });
                self.s.inputs.len() - 1
            }
        };
        let c = self.s.entry;
        let one = self.s.m.i32(1);
        let mut parity = [one; 2];
        for (col, bit) in parity.iter_mut().enumerate() {
            let Val::I32(bits) = self.load_input(pos, col as u8) else { return };
            let f = self.as_float(bits);
            let pixel = self.s.m.cast(c, Cast::FpToUi, f, self.s.t.i32);
            *bit = self.s.m.bin(c, Bin::And, pixel, one);
        }
        let mask = self.user_at(UserData {
            index: free + 3, slot: 0,
            root: RootType::Other(super::super::USER_LOD_MASK), dword: 0,
        });
        let y = self.s.m.bin(c, Bin::Shl, parity[1], one);
        let pixel = self.s.m.bin(c, Bin::Or, parity[0], y);
        let group = self.s.m.bin(c, Bin::LShr, mask, pixel);
        let keep = self.s.m.bin(c, Bin::And, group, one);
        let zero = self.s.m.i32(0);
        let kill = self.s.m.cmp(c, pred::EQ, keep, zero);
        self.s.op(c, "discard", Attr::NoUnwind, self.s.t.void, 82, &[kill]);
        self.has_discard = true;
    }

    /// Use the farther depth across the whole jitter neighbourhood. The
    /// caller only selects image_sample_lz with zero offsets. In reversed Z
    /// this can retain geometry, never reject more. The real depth target
    /// and its tests are unchanged.
    fn guarded_minimum(&mut self, c: usize, args: Vec<V>, channel: u32) -> V {
        let taps = GUARD_OFFSETS.map(|(x, y)| {
            let offset = [self.s.m.i32(x as u32), self.s.m.i32(y as u32)];
            self.gather_minimum(c, args.clone(), &offset, channel)
        });
        let a = self.binary(36, taps[0], taps[1]);
        let b = self.binary(36, taps[2], taps[3]);
        self.binary(36, a, b)
    }

    pub(super) fn min_gather(&mut self, c: usize, args: Vec<V>, point: &[V], channel: u32) -> V {
        let margin = self.x.mac.hiz_margin;
        // Diagnostic end point. Never modify the depth/stencil attachment.
        if margin == 100 {
            return self.s.m.f32(0);
        }
        let z = if self.x.mac.hiz_guard {
            self.guarded_minimum(c, args, channel)
        } else {
            self.gather_minimum(c, args, point, channel)
        };
        if margin == 0 {
            return z;
        }
        let scale = self.s.m.f32(occlusion_scale(margin).to_bits());
        self.s.m.bin(c, Bin::Mul, z, scale)
    }

    /// The minimum of the 2x2 texels a bilinear sample at `point` weighs, in
    /// channel `channel` (`Mac::min_gather`): one gather and three
    /// minimums. `args` holds the gather's view and sampler. From the WinMac
    /// port (GPL-3.0).
    fn gather_minimum(&mut self, c: usize, mut args: Vec<V>, point: &[V], channel: u32) -> V {
        args.extend(point);
        args.push(self.s.m.i32(channel));
        let g = self.s.op(c, "textureGather.f32", Attr::ReadOnly, self.s.t.res_ret, 73, &args);
        let mut m = self.s.m.extract(c, g, 0);
        for k in 1..4 {
            let x = self.s.m.extract(c, g, k);
            m = self.binary(36, m, x);
        }
        m
    }
}

const GUARD_OFFSETS: [(i32, i32); 4] = [(-1, -1), (1, -1), (-1, 1), (1, 1)];

#[test]
fn hiz_guard_covers_each_texel_once_and_keeps_the_original_footprint() {
    let mut seen = [[0; 4]; 4];
    for (x, y) in GUARD_OFFSETS {
        for j in 0..2 {
            for i in 0..2 {
                seen[(1 + y + j) as usize][(1 + x + i) as usize] += 1;
            }
        }
    }
    assert_eq!(seen, [[1; 4]; 4]);
}

fn occlusion_scale(margin: u8) -> f32 {
    f32::from(100u8.saturating_sub(margin)) / 100.0
}

#[test]
fn hiz_margin_only_relaxes_reversed_z() {
    assert_eq!(occlusion_scale(0), 1.0);
    assert_eq!(occlusion_scale(100), 0.0);
    for z in [0.0, 0.000001, 0.03, 1.0] {
        for i in 1..=100 {
            assert!(z * occlusion_scale(i) <= z * occlusion_scale(i - 1));
        }
    }
}
