//! The mip handles on the GPU, with no title: every level a handle shows
//! holds what the title's reads brought, through growths and drops; the
//! slots showing it change after its copies and before the lists of the same
//! submission; reads that fail, or land after their handle's release, leave
//! nothing behind. Needs the bridge (`crate::metal::tests`).

use std::time::{Duration, Instant};

use victory_formats::texture::Layout;
use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
use victory_shader::emit::{self, Options, test_programs};

use super::*;
use crate::descriptor::metal::{MetalHeap, late_queued, take_late};
use crate::metal::stream::{Attachment, RenderStage};
use crate::metal::texture::MetalTexture;
use crate::metal::{Handle, Metal, Program, RenderTargets, Stream, TextureArgs, blend_word};
use crate::pipeline::layout::layout;

/// These tests one at a time, and none beside those of `super::tests`, which
/// take the ops of every handle: they count the handles' textures.
pub(super) static ONE: Mutex<()> = Mutex::new(());

fn bridge(name: &str) -> Option<(&'static Metal, std::sync::MutexGuard<'static, ()>)> {
    let m = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some());
    if m.is_none() {
        println!("SKIPPED {name}: no Metal bridge or converter");
    }
    Some((m?, ONE.lock().unwrap_or_else(|e| e.into_inner())))
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 16) as usize % n
    }
}

/// A texture as the title's files have it: its description and its tiled
/// image, of random bytes.
struct Image {
    desc: [u32; 14],
    layout: Layout,
    bytes: Vec<u8>,
}

impl Image {
    fn new(dxgi: u32, (width, height): (u32, u32), slices: u32, mips: u32, mode: u32, seed: u64) -> Image {
        let desc = [3, 0, 0, 0, width, 0, height, slices | mips << 16, dxgi, 1, 0, mode, 0, 0];
        let layout = mipcard::placed_layout(&desc).expect("a layout");
        assert_eq!((layout.slices, layout.desc.mips), (slices, mips));
        let mut random = Random(seed);
        let mut bytes = vec![0u8; layout.size as usize];
        for c in bytes.chunks_mut(8) {
            c.copy_from_slice(&random.next().to_le_bytes()[..c.len()]);
        }
        Image { desc, layout, bytes }
    }

    fn range(&self, kind: Kind, first: u32, content: Option<Content>) -> Range {
        Range { kind, texinfo: 0x1000, class: 7, desc: self.desc, first, size: self.layout.size, cpu_read: false, shifted: false, content }
    }

    /// Level `level` of slice `slice`, its rows one after another.
    fn level(&self, level: u32, slice: u32) -> Vec<u8> {
        let (row, image, depth) = rows_of(&self.layout, level);
        assert_eq!(depth, 1);
        let mut out = vec![0u8; image as usize];
        self.layout.detile(&self.bytes, level, slice, &mut out, row as usize, image as usize).expect("detiled");
        out
    }

    /// Asks for the reads of levels `[from, to)` for `handle`'s open change,
    /// a read a slice: where each is to be written, and from where.
    fn reads(&self, handle: u64, from: u32, to: u32) -> Vec<(usize, usize, usize)> {
        (0..if from < to { self.layout.slices } else { 0 })
            .map(|slice| {
                let places = (from..to).map(|l| place(&self.layout, l, slice));
                let (a, b) = places.fold((u64::MAX, 0), |(a, b), (c, d)| (a.min(c), b.max(d)));
                (read_into(handle, a, b - a) as usize, a as usize, (b - a) as usize)
            })
            .collect()
    }

    /// The storage workers' part of `reads`: each in pieces, in any order.
    fn land(&self, reads: &[(usize, usize, usize)], random: &mut Random) {
        let mut pieces = Vec::new();
        for &(to, from, len) in reads {
            let mut at = 0;
            while at < len {
                let n = (1 + random.below(len)).min(len - at);
                pieces.push((to + at, from + at, n));
                at += n;
            }
        }
        for k in (1..pieces.len()).rev() {
            pieces.swap(k, random.below(k + 1));
        }
        for (to, from, n) in pieces {
            let into = destination(to, n);
            assert!(matches!(into, Destination::Buffer(_)));
            // SAFETY: the destination's memory, held by `into`.
            unsafe { std::ptr::copy_nonoverlapping(self.bytes[from..].as_ptr(), to as *mut u8, n) };
            landed(into, true);
        }
    }
}

/// What keeps other tests' submissions from draining this one's changes: held
/// from before their bytes land to [`submit_held`], where a test says when
/// they show.
type Held = std::sync::MutexGuard<'static, ()>;

fn hold() -> Held {
    crate::metal::queue::hold_late_alone()
}

/// [`submit_held`], held here.
fn submit(m: &Metal, lists: impl FnOnce(&mut Stream)) {
    submit_held(m, hold(), lists);
}

/// One submission: what waits for the handles, the slots' late entries, then
/// `lists`.
fn submit_held(m: &Metal, alone: Held, lists: impl FnOnce(&mut Stream)) {
    let mut s = Stream::default();
    let (staging, drained) = mipcard::drain(&mut s);
    let (late, taken) = take_late(&mut s);
    lists(&mut s);
    let serial = (!s.is_empty()).then(|| m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}")));
    mipcard::drained(drained);
    late_queued(taken);
    drop(alone);
    if let Some(serial) = serial {
        assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
    }
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    drop((staging, late));
}

/// The bytes of `t`'s title levels from `first` on, by level and slice.
fn downloaded(m: &Metal, t: &MetalTexture, image: &Image, first: u32) -> Vec<Vec<u8>> {
    let l = &image.layout;
    let mut at = 0u64;
    let mut parts = Vec::new();
    for level in first..l.desc.mips {
        for slice in 0..l.slices {
            let (row, bytes, _) = rows_of(l, level);
            let pitch = row.next_multiple_of(256);
            parts.push((level, slice, at, row, pitch, bytes / row));
            at += pitch * (bytes / row);
        }
    }
    let out = m.new_buffer((at as usize).next_multiple_of(1 << 16)).expect("a buffer");
    let mut s = Stream::default();
    for &(level, slice, at, _, pitch, rows) in &parts {
        let size = [(l.desc.width >> level).max(1), (l.desc.height >> level).max(1), 1];
        s.download(t.handle, level - t.drop, slice, [0; 3], size, out.handle, at, pitch, pitch * rows);
    }
    let serial = m.submit(&mut s).expect("submitted");
    assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0);
    let levels = parts
        .iter()
        .map(|&(_, _, at, row, pitch, rows)| {
            (0..rows)
                .flat_map(|r| {
                    // SAFETY: the GPU finished; inside the buffer.
                    unsafe { std::slice::from_raw_parts((out.cpu as u64 + at + r * pitch) as *const u8, row as usize) }.to_vec()
                })
                .collect()
        })
        .collect();
    m.release(out.handle);
    levels
}

/// What `handle` shows is `image`'s levels from `first` on, whole.
fn check(m: &Metal, handle: u64, image: &Image, first: u32, what: &str) {
    let t = mipcard::shown_and_ident(handle, false, None).0.unwrap_or_else(|| panic!("{what}: nothing shown"));
    assert!(t.card);
    assert_eq!((t.drop, t.mips), (first, image.layout.desc.mips), "{what}");
    let want: Vec<Vec<u8>> =
        (first..image.layout.desc.mips).flat_map(|l| (0..image.layout.slices).map(move |s| (l, s))).map(|(l, s)| image.level(l, s)).collect();
    let got = downloaded(m, &t, image, first);
    for (k, (got, want)) in got.iter().zip(&want).enumerate() {
        let (level, slice) = (first + k as u32 / image.layout.slices, k as u32 % image.layout.slices);
        assert!(got == want, "{what}: level {level} of slice {slice} differs");
    }
}

/// The handles' textures that stand, waited for: the late entries and the
/// submissions that hold one go a little after.
fn none_left(what: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    while mipcard::standing() != 0 {
        assert!(Instant::now() < until, "{what}: {} textures left", mipcard::standing());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A texture's life under a handle, in the formats the title streams, as a
/// plain texture, an array and a cube, in two tilings: three levels, six, two
/// and all; each time every level shown is the image's, and at the end the
/// same as the texture the title's memory path makes of the same bytes.
#[test]
fn every_level_shown_is_the_images_through_growths_and_drops() {
    let name = "every_level_shown_is_the_images_through_growths_and_drops";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    // BC1, BC5, BC7, BC6H, RGBA8.
    for dxgi in [71, 83, 98, 95, 28] {
        for (size, slices) in [((256u32, 256u32), 1), ((256, 128), 3), ((128, 128), 6)] {
            for mode in [0, 0x109] {
                let mips = 32 - size.0.leading_zeros();
                let image = Image::new(dxgi, size, slices, mips, mode, random.next());
                let what = format!("format {dxgi}, {size:?}, {slices} slices, mode {mode:#x}");
                let handle = hand_out(&image.range(Kind::InPlace, mips - 3, None));
                let reads = image.reads(handle, mips - 3, mips);
                issued(handle);
                let held = hold();
                image.land(&reads, &mut random);
                assert!(!reads_pending(handle));
                assert!(mipcard::shown_and_ident(handle, false, None).0.is_none(), "{what}: shown before its uploads are recorded");
                submit_held(m, held, |_| {});
                check(m, handle, &image, mips - 3, &what);
                let mut before = mips - 3;
                for first in [mips - 6, mips - 2, 0, 1] {
                    let uploaded = mipcard::uploaded();
                    set_levels(handle, first);
                    let reads = image.reads(handle, first, before.max(first));
                    issued(handle);
                    image.land(&reads, &mut random);
                    submit(m, |_| {});
                    check(m, handle, &image, first, &format!("{what}: from level {first}, before from {before}"));
                    // The levels read count, not those copied on the card; a drop counts nothing.
                    let new: u64 = (first..before.max(first)).map(|l| rows_of(&image.layout, l).1 * u64::from(slices)).sum();
                    assert_eq!(mipcard::uploaded() - uploaded, new, "{what}: bytes uploaded, {before} to {first}");
                    before = first;
                }
                // Whole, read into a range of its own in one piece.
                let whole = hand_out(&image.range(Kind::Whole, 0, None));
                let at = read_into(whole, 0, image.layout.size) as usize;
                issued(whole);
                image.land(&[(at, 0, image.bytes.len())], &mut random);
                submit(m, |_| {});
                check(m, whole, &image, 0, &format!("{what}: whole"));
                // The same bytes in title memory, uploaded as the title's textures are.
                let mut memory = vec![0u8; image.bytes.len() + (1 << 16)];
                let at = memory.as_mut_ptr() as usize;
                let at = at.next_multiple_of(1 << 16) - at;
                memory[at..][..image.bytes.len()].copy_from_slice(&image.bytes);
                let old = crate::resource::texture_at(memory[at..].as_ptr() as u64, &image.desc).expect("a resource");
                let old = crate::metal::texture::texture(old).expect("a texture");
                let mut s = Stream::default();
                let staging = old.refresh(1, &mut s);
                let serial = m.submit(&mut s).expect("submitted");
                assert!(m.wait(serial, Duration::from_secs(20)) >= serial);
                drop(staging);
                if old.drop == 0 {
                    let new = mipcard::shown_and_ident(whole, false, None).0.expect("shown");
                    assert!(downloaded(m, &old, &image, 0) == downloaded(m, &new, &image, 0), "{what}: not the old path's texture");
                }
                release(handle);
                release(whole);
            }
        }
    }
    none_left(name);
    assert_eq!(BUFFERS.load(Relaxed), 0);
}

const RGBA32_FLOAT: u64 = 125;

/// Two targets: what a mesh program read of slot `SLOT` (in its own stage or
/// in the kernel of a pulled draw), and what the pixel program read.
struct Picture {
    m: &'static Metal,
    heap: Arc<MetalHeap>,
    /// The title's heap memory.
    records: Box<[[u32; 4]; 8]>,
    mesh: (Handle, [u64; 3], Vec<u8>),
    pull: (Handle, [u64; 3], Vec<u8>, Handle, u64, u64, u64),
    targets: [Handle; 2],
    out: crate::metal::SharedBuffer,
    /// (Its pulled draws take as much of the ring as `pull_merge_tests`'s: a
    /// vertex of 32 bytes, 32 threads.)
    ring: std::cell::RefCell<std::sync::MutexGuard<'static, u64>>,
}

const SLOT: u32 = 5;

impl Picture {
    fn new(m: &'static Metal) -> Picture {
        let pixel_root = RootLayout { params: Vec::new(), samplers: Vec::new(), flags: RootLayout::flags_for(true) };
        let pixel = with_root_signature(&test_programs::texture_pixel(SLOT), &pixel_root.serialize()).expect("pixel program");
        let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
        for k in 0..2 {
            targets.colors[k] = RGBA32_FLOAT;
            targets.blend[k] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
        }
        // The table of slot `SLOT`, 32 bytes a slot, wherever the root signature has the user data.
        let arguments = |layout: &crate::pipeline::layout::Layout| {
            let (mut out, mut places) = (Vec::new(), Vec::new());
            for param in &layout.root.params {
                match param.kind {
                    ParamKind::Constants { dwords } => {
                        out.extend((SLOT * 32).to_le_bytes());
                        out.resize(out.len() + 4 * (dwords as usize - 1), 0);
                    }
                    kind => {
                        out.resize(out.len().next_multiple_of(8), 0);
                        places.push((kind, out.len() as u64));
                        out.extend([0u8; 8]);
                    }
                }
            }
            (out, places)
        };
        let host = test_programs::textured_mesh(Options::default()).expect("translated");
        let mesh_layout = layout(&[(&host, Visibility::Mesh)], false, true);
        let program = with_root_signature(&host.dxil, &mesh_layout.root.for_stage(Visibility::Mesh).serialize()).expect("mesh program");
        let mesh = m.render_pipeline(Program::Mesh(&program), Some(&pixel), &targets, &[]).expect("mesh pipeline");
        let host = test_programs::textured_mesh(Options { mesh_pull: true, ..Options::default() }).expect("translated");
        let (stride, vertex, compute) = emit::pull_parts(&host.dxil).expect("a compute form");
        let pull_layout = layout(&[(&host, Visibility::All)], true, true);
        let compute = with_root_signature(&compute, &pull_layout.root.for_stage(Visibility::All).serialize()).expect("compute form");
        let compute = m.compute_pipeline(&compute).expect("compute pipeline");
        let ring = Param {
            kind: ParamKind::Srv,
            register: u32::from(emit::PULL_RING),
            space: emit::ROOT_CBV_SPACE,
            visibility: Visibility::Vertex,
        };
        let vertex_root = RootLayout { params: vec![ring], samplers: Vec::new(), flags: RootLayout::flags_for(false) };
        let vertex = with_root_signature(&vertex, &vertex_root.serialize()).expect("vertex program");
        let render = m.render_pipeline(Program::Vertex(&vertex), Some(&pixel), &targets, &[]).expect("pull pipeline");
        let (pull_arguments, places) = arguments(&pull_layout);
        let at = |srv: bool| places.iter().find(|(k, _)| matches!(k, ParamKind::Srv) == srv).expect("the record or the ring").1;
        let target = || {
            let args = TextureArgs { kind: 2, format: RGBA32_FLOAT, width: 4, height: 4, usage: 1 | 4, storage: 0, ..Default::default() };
            m.texture(args).expect("a target").handle
        };
        Picture {
            m,
            heap: MetalHeap::new(false, 8).expect("a heap"),
            records: Box::new([[0; 4]; 8]),
            mesh: (mesh.handle, mesh.threads, arguments(&mesh_layout).0),
            pull: (compute.handle, compute.threads, pull_arguments, render.handle, at(true), at(false), u64::from(stride)),
            targets: [target(), target()],
            out: m.new_buffer(1 << 16).expect("a buffer"),
            ring: std::cell::RefCell::new(crate::metal::pull_merge_tests::ring_cursor()),
        }
    }

    /// The title writes slot [`SLOT`] as a view of `handle` from `first` on.
    fn view(&mut self, image: &Image, handle: u64, first: u32) {
        let mut desc = [0u32; 16];
        desc[..6].copy_from_slice(&[image.desc[8], 4, 0x1688, 0, first, image.layout.desc.mips - first]);
        (desc[10], desc[11]) = (handle as u32, (handle >> 32) as u32);
        let slot = self.records[SLOT as usize].as_mut_ptr() as u64;
        // SAFETY: our descriptions and slot.
        unsafe { super::view(&image.desc, &desc, slot) };
        self.heap.mirror(SLOT, slot);
    }

    /// A pass that draws with the mesh pipeline, or as a pulled draw, and
    /// its two targets' texels into `out` from `row`.
    fn draw(&self, s: &mut Stream, pulled: bool, row: u64) {
        let colors = self.targets.map(|texture| (Attachment { texture, load: 1, ..Default::default() }, [-1.0f32; 4]));
        s.pass(&colors, None, None, (4, 4), 1, 1);
        s.render_pipeline(if pulled { self.pull.3 } else { self.mesh.0 }, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, 4.0, 4.0, 0.0, 1.0]]);
        s.scissors(&[[0, 0, 4, 4]]);
        let heaps = (self.heap.handle(), 0);
        // (The pixel program binds the heap alone; a dword so that it is bound.)
        s.args(RenderStage::Fragment, heaps, &[0; 4]);
        if pulled {
            let (pipeline, threads, arguments, _, record, ring, stride) = &self.pull;
            s.pull_args(heaps, arguments, *record, *ring, *pipeline, *stride, *threads, 0, (0, 1), false);
            s.draw_mesh([1, 1, 1], *threads);
            **self.ring.borrow_mut() += crate::metal::pull_merge_tests::need(1);
        } else {
            s.args(RenderStage::Mesh, heaps, &self.mesh.2);
            s.draw_mesh([1, 1, 1], self.mesh.1);
        }
        s.end_pass();
        for (k, &t) in self.targets.iter().enumerate() {
            s.download(t, 0, 0, [0; 3], [4, 4, 1], self.out.handle, (row * 2 + k as u64) * 4096, 256, 1024);
        }
    }

    /// The two targets' first texels written by [`Picture::draw`] at `row`
    /// (each target all of one colour), as bytes.
    fn colours(&self, row: u64, what: &str) -> [[u8; 4]; 2] {
        std::array::from_fn(|k| {
            // SAFETY: the GPU finished; inside the buffer.
            let at = |x: u64, y: u64| unsafe { ((self.out.cpu as u64 + (row * 2 + k as u64) * 4096 + y * 256 + x * 16) as *const [f32; 4]).read() };
            let first = at(0, 0);
            assert!((0..16).all(|i| at(i % 4, i / 4) == first), "{what}: target {k} is not of one colour");
            first.map(|c| (c * 255.0).round() as u8)
        })
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        for h in [self.mesh.0, self.pull.0, self.pull.3, self.targets[0], self.targets[1], self.out.handle] {
            self.m.release(h);
        }
    }
}

/// The order within a submission and between submissions: an upload into a
/// change's texture, the copies of the levels it keeps and the slot's new
/// entry come before the passes of the same submission, whose mesh stage (or
/// pulled draw's kernel) and pixel stage both read the slot; passes submitted
/// before, still to run, read the texture before. Views written once: a
/// view made before its bytes came shows them after, and what the slot showed
/// until then.
#[test]
fn a_slot_changes_after_its_copies_and_before_the_passes_of_its_submission() {
    let name = "a_slot_changes_after_its_copies_and_before_the_passes_of_its_submission";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (512, 512), 1, 10, 0x109, 77);
    let texel = |level: u32| <[u8; 4]>::try_from(&image.level(level, 0)[..4]).unwrap();
    let texels: Vec<[u8; 4]> = (0..10).map(texel).collect();
    assert!((0..10).all(|a| (0..a).all(|b| texels[a] != texels[b])), "each level tells itself");
    let content = |path| Some(Content { path, index: 3 });
    let handle = hand_out(&image.range(Kind::InPlace, 6, content(0x5151)));
    // Made before its bytes come: zeros.
    picture.view(&image, handle, 6);
    submit(m, |s| {
        picture.draw(s, false, 0);
        picture.draw(s, true, 1);
    });
    assert_eq!((picture.colours(0, name), picture.colours(1, name)), ([[0; 4]; 2], [[0; 4]; 2]), "nothing to show yet");
    let reads = image.reads(handle, 6, 10);
    issued(handle);
    let mut first_held = Some(hold());
    image.land(&reads, &mut random);
    let mut shown = [0u8; 4];
    let mut before = 6;
    for (round, first) in [6u32, 3, 7, 1, 0, 5, 2].into_iter().enumerate() {
        let what = format!("{name}: round {round}, from level {first}");
        // (A drop is complete once it is issued: held from here.)
        let held = first_held.take().unwrap_or_else(hold);
        if round > 0 {
            set_levels(handle, first);
            let reads = image.reads(handle, first, before.max(first));
            issued(handle);
            // (The title writes its view of the new levels before they have landed.)
            picture.view(&image, handle, first);
            image.land(&reads, &mut random);
        }
        // Work before: many passes, still to run when the change is recorded.
        let mut s = Stream::default();
        for _ in 0..200 {
            picture.draw(&mut s, round % 2 == 0, 2);
        }
        let old = m.submit(&mut s).expect("submitted");
        submit_held(m, held, |s| {
            picture.draw(s, false, 0);
            picture.draw(s, true, 1);
        });
        assert!(m.wait(old, Duration::from_secs(20)) >= old);
        let now = texels[first as usize];
        assert_eq!(picture.colours(0, &what), [now; 2], "{what}: the mesh pipeline's stages");
        assert_eq!(picture.colours(1, &what), [now; 2], "{what}: the pulled draw's");
        assert_eq!(picture.colours(2, &what), [shown; 2], "{what}: the work before");
        (shown, before) = (now, first);
    }
    // Another handle of levels this one held before: the texture kept of them, with no read.
    let kept = hand_out(&image.range(Kind::Whole, 0, content(0x5151)));
    assert!(!wants_reads(kept), "{name}: kept from round 4");
    issued(kept);
    picture.view(&image, kept, 0);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texels[0]; 2], "a kept texture");
    release(kept);
    // One of levels nobody has, with nothing landed: the slot shows the levels another handle has meanwhile.
    set_levels(handle, 8);
    issued(handle);
    submit(m, |_| {});
    let other = hand_out(&image.range(Kind::Whole, 4, content(0x5151)));
    assert!(wants_reads(other));
    let reads = image.reads(other, 4, 10);
    issued(other);
    picture.view(&image, other, 4);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texels[8]; 2], "the levels another handle has of it");
    image.land(&reads, &mut random);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texels[4]; 2], "then its own");
    // A handle released: the slot keeps its texture till it is written again.
    release(handle);
    release(other);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texels[4]; 2], "released, still shown");
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// An exact preview already wrote the first level set. Skip only that
/// duplicate write, even when an alternate is available for the next handle.
#[test]
fn an_exact_preview_skips_only_its_own_first_exchange_write() {
    let name = "an_exact_preview_skips_only_its_own_first_exchange_write";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x50a3_e5c7);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let content = Some(Content { path: 0xcea0_0203, index: 29 });
    let texel = |level| <[u8; 4]>::try_from(&image.level(level, 0)[..4]).unwrap();
    assert_ne!(texel(3), texel(6));
    let warm = hand_out(&image.range(Kind::Whole, 3, content));
    let reads = image.reads(warm, 3, 9);
    issued(warm);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    release(warm);

    let next = hand_out(&image.range(Kind::InPlace, 3, content));
    assert!(!wants_reads(next));
    let writes = || crate::descriptor::metal::late_writes().0;
    let before = writes();
    picture.view(&image, next, 3);
    assert_eq!(writes(), before + 1);
    let preview = crate::switch::on("VICTORY_MIP_PREVIEW")
        && !std::env::var("VICTORY_METAL_MIP_KEEP").is_ok_and(|s| s.trim() == "0");
    issued(next);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(3); 2]);
    assert_eq!(writes(), before + if preview { 1 } else { 2 }, "only a matching preview saves a write");

    let before = writes();
    set_levels(next, 6);
    issued(next);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(writes(), before + 1, "a later exchange must update the same slot");
    assert_eq!(picture.colours(0, name), [texel(6); 2]);

    // RGBA8 takes the live alternate instead of the cached BC-only
    // fine preview. The exact cache hit must still replace that alternate.
    let last = hand_out(&image.range(Kind::Whole, 3, content));
    assert!(!wants_reads(last));
    picture.view(&image, last, 3);
    submit(m, |s| picture.draw(s, false, 0));
    if !std::env::var("VICTORY_METAL_MIP_KEEP").is_ok_and(|s| s.trim() == "0") {
        assert_eq!(picture.colours(0, name), [texel(6); 2]);
    }
    let before = writes();
    issued(last);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(writes(), before + 1, "the slot held another backing");
    assert_eq!(picture.colours(0, name), [texel(3); 2]);
    release(next);
    release(last);
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// A writable view cannot take another handle's texture, even temporarily.
/// The late entry must use the UAV's level word and cover only that level.
#[test]
fn writable_mip_slots_never_borrow_and_keep_their_kind_at_the_exchange() {
    let name = "writable_mip_slots_never_borrow_and_keep_their_kind_at_the_exchange";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x7628_ca05);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let content = Some(Content { path: 0xcea0_0201, index: 12 });
    let old = hand_out(&image.range(Kind::Whole, 6, content));
    let coarse = image.reads(old, 6, 9);
    issued(old);
    image.land(&coarse, &mut random);
    submit(m, |_| {});
    let new = hand_out(&image.range(Kind::Whole, 3, content));
    let fine = image.reads(new, 3, 9);
    issued(new);

    let heap = MetalHeap::new(false, 8).unwrap();
    let mut words = Box::new([[0u32; 4]; 8]);
    let mut bind = |h: u64, writable: bool| {
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(if writable { &[28, 4, 4, 0, 0, 0] } else { &[28, 4, 0x1688, 0, 0, 9] });
        (d[10], d[11]) = (h as u32, (h >> 32) as u32);
        let slot = words[SLOT as usize].as_mut_ptr() as u64;
        if writable {
            crate::descriptor::create_placed_uav(std::ptr::null(), &image.desc, &d, slot);
        } else {
            // SAFETY: the descriptions and slot belong to this test.
            unsafe { super::view(&image.desc, &d, slot) };
        }
        heap.mirror(SLOT, slot);
        submit(m, |_| {});
        heap.entry_at(SLOT)
    };
    let null = bind(0, true);
    let prior = bind(old, false);
    assert_ne!(prior.view, null.view);
    let (t, keep, stood) = mipcard::shown_and_ident(new, true, None);
    assert!(t.is_none() && !stood && keep == 0, "neither a borrowed texture nor a prior-slot key");
    assert_eq!(bind(new, true), null, "an old slot cannot supply writable storage");
    image.land(&fine, &mut random);
    submit(m, |_| {});
    let own = mipcard::shown_and_ident(new, true, None);
    assert!(!own.2 && own.1 == 0);
    let t = own.0.expect("own level set");
    let view = t.view((t.format, t.kind, 4, 1, 0, 1, 0)).unwrap().resource_id;
    assert_ne!(view, t.resource_id);
    assert_eq!(heap.entry_at(SLOT).view, view, "the exchange preserves the requested UAV level");
    assert_eq!(bind(new, true).view, view);
    drop(t);
    check(m, old, &image, 6, name);
    check(m, new, &image, 3, name);
    release(new);
    release(old);
    drop(heap);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// Rewriting a slot before the first exchange must discard any earlier
/// proof. Different handles can name the same image and the same backing.
#[test]
fn a_preview_proof_does_not_follow_a_rewritten_slot() {
    let name = "a_preview_proof_does_not_follow_a_rewritten_slot";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x37c1_61a2);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let content = Some(Content { path: 0xcea0_0204, index: 31 });
    let texel = |l| <[u8; 4]>::try_from(&image.level(l, 0)[..4]).unwrap();
    let keep = !std::env::var("VICTORY_METAL_MIP_KEEP").is_ok_and(|s| s.trim() == "0");
    let preview = keep && crate::switch::on("VICTORY_MIP_PREVIEW");
    let warm = hand_out(&image.range(Kind::Whole, 3, content));
    let reads = image.reads(warm, 3, 9);
    issued(warm);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    release(warm);

    // Mark a successful full view, then rewrite the very same handle's
    // slot when another handle shows a different level set of the image.
    let fine = hand_out(&image.range(Kind::InPlace, 3, content));
    assert!(!wants_reads(fine));
    picture.view(&image, fine, 3);
    submit(m, |s| picture.draw(s, true, 0));
    if preview {
        assert_eq!(picture.colours(0, name), [texel(3); 2]);
    }
    let coarse = hand_out(&image.range(Kind::Whole, 6, content));
    let reads = image.reads(coarse, 6, 9);
    issued(coarse);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    picture.view(&image, fine, 0);
    submit(m, |s| picture.draw(s, false, 0));
    if keep {
        assert_eq!(picture.colours(0, name), [texel(6); 2], "the prior handle is preferred for RGBA8");
    }
    issued(fine);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texel(3); 2], "replace the alternate");

    // Now rewrite a successful preview on the same handle as a UAV.
    // Before its exchange it cannot borrow, even from an identical backing.
    let writable = hand_out(&image.range(Kind::Whole, 3, content));
    assert!(!wants_reads(writable));
    picture.view(&image, writable, 3);
    submit(m, |_| {});
    let mut d = [0u32; 16];
    d[..6].copy_from_slice(&[28, 4, 4, 0, 0, 0]);
    (d[10], d[11]) = (writable as u32, (writable >> 32) as u32);
    let slot = picture.records[SLOT as usize].as_mut_ptr() as u64;
    crate::descriptor::create_placed_uav(std::ptr::null(), &image.desc, &d, slot);
    picture.heap.mirror(SLOT, slot);
    submit(m, |_| {});
    let before = picture.heap.entry_at(SLOT).view;
    issued(writable);
    submit(m, |_| {});
    let own = mipcard::shown_and_ident(writable, true, None).0.expect("the UAV owns this level set");
    let uav = own.view((own.format, own.kind, 4, 1, 0, 1, 0)).unwrap().resource_id;
    assert_ne!(before, uav);
    assert_eq!(picture.heap.entry_at(SLOT).view, uav, "the previous SRV proof cannot cover a UAV");
    drop(own);

    // A stale registration left behind by a skipped first exchange must
    // never touch another handle's slot on a later drop.
    let stale = hand_out(&image.range(Kind::InPlace, 3, content));
    assert!(!wants_reads(stale));
    picture.view(&image, stale, 3);
    picture.view(&image, fine, 4);
    issued(stale);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(4); 2]);
    set_levels(stale, 6);
    issued(stale);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texel(4); 2], "another record owns the slot");
    for handle in [fine, coarse, writable, stale] {
        release(handle);
    }
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// Multiple heaps, stripes, writable slots and stale records in one
/// exchange. A second drop exercises the displaced texture holds and the
/// keys kept after pruning the stale registrations.
#[test]
fn batched_mip_slots_keep_each_generation_and_view_kind() {
    let name = "batched_mip_slots_keep_each_generation_and_view_kind";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x2ccc_15ad);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let other = hand_out(&image.range(Kind::Whole, 4, None));
    let reads = image.reads(other, 4, 9);
    issued(other);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    let handle = hand_out(&image.range(Kind::InPlace, 3, None));
    let reads = image.reads(handle, 3, 9);
    issued(handle);
    let heaps = [MetalHeap::new(false, 520).unwrap(), MetalHeap::new(false, 520).unwrap()];
    let mut words = vec![[0u32; 4]; 1041];
    let mut bind = |h: &MetalHeap, record: usize, index: u32, owner: u64, write: bool, level: u32| {
        let mut desc = [0u32; 16];
        desc[0] = 28;
        desc[1] = 4;
        desc[2] = if write { level } else { 0x1688 };
        if !write {
            desc[4] = level;
            desc[5] = 1;
        }
        (desc[10], desc[11]) = (owner as u32, (owner >> 32) as u32);
        let slot = words[record].as_mut_ptr() as u64;
        if write {
            crate::descriptor::create_placed_uav(std::ptr::null(), &image.desc, &desc, slot);
        } else {
            // SAFETY: the descriptions and slot belong to this test.
            unsafe { super::view(&image.desc, &desc, slot) };
        }
        h.mirror(index, slot);
    };
    let indices: Vec<u32> = (0..48).chain([254, 255, 256, 257, 511, 512, 513, 519]).collect();
    let orphan = MetalHeap::new(false, 8).unwrap();
    bind(&orphan, 1040, 5, handle, false, 3);
    for (id, h) in heaps.iter().enumerate() {
        for &index in &indices {
            bind(h, 520 * id + index as usize, index, handle, index % 2 == 1, 3 + index % 5);
        }
    }
    submit(m, |_| {});
    drop(orphan);
    let mut live = 0;
    for (id, h) in heaps.iter().enumerate() {
        for &index in &indices {
            if index % 7 == id as u32 {
                bind(h, 520 * id + index as usize, index, other, false, 5);
            } else {
                live += 1;
            }
        }
    }
    drop(bind);
    submit(m, |_| {});
    let other_tex = mipcard::shown_and_ident(other, false, None).0.unwrap();
    let other_view = other_tex.view((other_tex.format, other_tex.kind, 5, 1, 0, 1, 0)).unwrap().resource_id;
    drop(other_tex);
    for first in [3, 6] {
        let alone = hold();
        let before = crate::descriptor::metal::late_writes().0;
        if first == 3 {
            image.land(&reads, &mut random);
        } else {
            set_levels(handle, first);
            issued(handle);
        }
        submit_held(m, alone, |_| {});
        assert_eq!(crate::descriptor::metal::late_writes().0 - before, live, "only current slots");
        let t = mipcard::shown_and_ident(handle, false, None).0.unwrap();
        assert_eq!(t.drop, first);
        for (id, h) in heaps.iter().enumerate() {
            for &index in &indices {
                let expected = if index % 7 == id as u32 {
                    other_view
                } else {
                    t.view((t.format, t.kind, 3 + index % 5, 1, 0, 1, 0)).unwrap().resource_id
                };
                assert_eq!(h.entry_at(index).view, expected, "heap {id}, slot {index}, resident {first}");
            }
        }
        drop(t);
        check(m, handle, &image, first, name);
    }
    release(handle);
    release(other);
    drop(heaps);
    none_left(name);
}

/// The title's order once its reads have landed: the exchange is recorded and
/// submitted behind work that still reads the slot, and only then does the
/// title write its view again in the same slot, when the handle shows the new
/// texture already. The work before reads the old texture to its end; what
/// is submitted after reads the new one.
#[test]
fn a_view_written_again_after_the_exchange_waits_for_the_work_before() {
    let name = "a_view_written_again_after_the_exchange_waits_for_the_work_before";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0xFEDC_BA98_7654_3211);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (512, 512), 1, 10, 0x109, 78);
    let texel = |level: u32| <[u8; 4]>::try_from(&image.level(level, 0)[..4]).unwrap();
    let mut handle = hand_out(&image.range(Kind::InPlace, 6, None));
    let reads = image.reads(handle, 6, 10);
    issued(handle);
    let held = hold();
    image.land(&reads, &mut random);
    picture.view(&image, handle, 6);
    submit_held(m, held, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(6); 2]);
    let mut before = 6;
    for (round, first) in [3u32, 1, 0, 2, 5].into_iter().enumerate() {
        let what = format!("{name}: round {round}, from level {first}");
        let held = hold();
        // Work before, still to run.
        let mut s = Stream::default();
        for _ in 0..400 {
            picture.draw(&mut s, round % 2 == 0, 2);
        }
        let old = m.submit(&mut s).expect("submitted");
        // A handle of its own every other round (the title's whole ranges), else the same one's levels.
        let gone = (round % 2 == 1).then(|| std::mem::replace(&mut handle, hand_out(&image.range(Kind::Whole, first, None))));
        let reads = if gone.is_some() {
            image.reads(handle, first, 10)
        } else {
            set_levels(handle, first);
            image.reads(handle, first, before.max(first))
        };
        issued(handle);
        image.land(&reads, &mut random);
        let mut s = Stream::default();
        let (staging, drained) = mipcard::drain(&mut s);
        let (late, taken) = take_late(&mut s);
        let exchange = m.submit(&mut s).expect("submitted");
        mipcard::drained(drained);
        late_queued(taken);
        assert!(mipcard::shown_and_ident(handle, false, None).0.is_some(), "{what}: shown from its exchange on");
        assert!(m.completed() < old, "{what}: the work before is over already, nothing is tested");
        picture.view(&image, handle, first);
        if let Some(gone) = gone {
            release(gone);
        }
        submit_held(m, held, |s| picture.draw(s, round % 2 == 1, 0));
        assert!(m.wait(exchange, Duration::from_secs(20)) >= exchange);
        drop((staging, late));
        assert_eq!(picture.colours(2, &what), [texel(before); 2], "{what}: the work before");
        assert_eq!(picture.colours(0, &what), [texel(first); 2], "{what}: the work after");
        before = first;
    }
    release(handle);
    submit(m, |_| {});
    drop(picture);
    none_left(name);
}

/// Eligibility follows actual publication, including when another handle
/// has already published the same content. Unavailable means wait as before.
#[test]
fn a_finer_view_requires_its_own_recorded_complete_exchange() {
    let name = "a_finer_view_requires_its_own_recorded_complete_exchange";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x62a3_11c6);
    for (i, kind) in [Kind::Whole, Kind::InPlace].into_iter().enumerate() {
        let image = Image::new(71, (256, 128), 1, 9, 0x109, random.next());
        let id = Some(Content { path: 0xcca0_0200, index: i as u32 });
        let range = image.range(kind, 2, id);
        let ready = |h| ready_for_finer_view(h, range.texinfo, 2, 4);
        let h = hand_out(&range);
        let reads = image.reads(h, 2, 9);
        issued(h);
        assert!(!ready(h));
        let held = hold();
        image.land(&reads, &mut random);
        assert!(!ready(h));
        submit_held(m, held, |_| {});
        assert!(ready(h));
        assert!(!ready_for_finer_view(h, range.texinfo + 1, 2, 4));
        assert!(!ready_for_finer_view(h, range.texinfo, 1, 4));
        assert!(!ready_for_finer_view(h, range.texinfo, 2, 2));
        assert!(!ready_for_finer_view(h, range.texinfo, 2, 9));
        with_mips(|_| assert!(!ready(h), "lookup must never wait"));
        check(m, h, &image, 2, name);

        let both = hand_out(&range);
        assert!(!wants_reads(both));
        let held = hold();
        issued(both);
        assert!(!ready(both), "other handle is not permission");
        submit_held(m, held, |_| {});
        assert!(ready(both));
        if kind == Kind::InPlace {
            set_levels(h, 1);
            assert!(!ready(h), "another change pending");
            let more = image.reads(h, 1, 2);
            issued(h);
            image.land(&more, &mut random);
            submit(m, |_| {});
            assert!(!ready(h), "old target has changed");
        }
        release(both);
        release(h);
        assert!(!ready(h) && !ready(both));
        submit(m, |_| {});
    }
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// Reuse a complete chain without changing the number, base or contents
/// of levels seen through the new handle. Verify bytes on the card, including
/// the last sub-block levels. Also exercise eviction before the copy records.
#[test]
fn resident_tail_skips_reads_and_matches_every_requested_level() {
    let name = "resident_tail_skips_reads_and_matches_every_requested_level";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x521A_6154);
    let mut total = 0;
    for dxgi in [71, 83, 95, 98] {
        for mode in [0, 0x109] {
            let content = Content { path: 0xdcee_0200 + dxgi, index: mode };
            let image = Image::new(dxgi, (256, 128), 1, 9, mode, random.next());
            let request = |kind, first| image.range(kind, first, Some(content));
            let forget = |first| with_mips(|m| {
                let name = Name { path: content.path, index: content.index, first };
                if let Some(s) = m.store.by_name.remove(&name) {
                    assert_eq!(s.users, 0);
                    assert_eq!(m.store.kept.remove(&s.since), Some(name));
                    m.store.kept_bytes -= s.bytes;
                }
            });
            TEST_REUSE_TAIL.set(Some(true));
            let src = hand_out(&request(Kind::InPlace, 1));
            assert!(wants_reads(src));
            let reads = image.reads(src, 1, 9);
            issued(src);
            let held = hold();
            image.land(&reads, &mut random);
            let waiting = hand_out(&request(Kind::Whole, 4));
            assert!(wants_reads(waiting), "an unrecorded source is not usable");
            release(waiting);
            submit_held(m, held, |_| {});
            check(m, src, &image, 1, "finer source");

            TEST_REUSE_TAIL.set(Some(false));
            let off = hand_out(&request(Kind::Whole, 4));
            assert!(wants_reads(off), "the ordinary path still requests a read");
            release(off);
            TEST_REUSE_TAIL.set(Some(true));
            for (cpu_read, shifted) in [(true, false), (false, true)] {
                let item = hand_out(&Range { cpu_read, shifted, ..request(Kind::Whole, 4) });
                assert!(wants_reads(item));
                release(item);
            }

            let uploaded = mipcard::uploaded();
            let held = hold();
            let handle = hand_out(&request(Kind::InPlace, 5));
            assert!(!wants_reads(handle), "recorded source holds the requested levels");
            issued(handle);
            assert!(!reads_pending(handle));
            assert!(mipcard::shown_and_ident(handle, false, None).0.is_none());
            submit_held(m, held, |_| {});
            check(m, handle, &image, 5, "first request");

            let held = hold();
            assert_eq!(set_levels(handle, 3), None);
            assert!(!wants_reads(handle), "growth can copy all six levels");
            issued(handle);
            release(src);
            forget(1);
            submit_held(m, held, |_| {});
            check(m, handle, &image, 3, "source evicted before drain");
            // A further exact hit can use the copy immediately.
            let exact = hand_out(&request(Kind::Whole, 3));
            assert!(!wants_reads(exact));
            issued(exact);
            submit(m, |_| {});
            check(m, exact, &image, 3, "exact hit on copied tail");
            assert_eq!(mipcard::uploaded(), uploaded, "no staging uploads");
            release(exact);
            release(handle);
            forget(3);
            forget(5);
            none_left(name);
            total += 1;
        }
    }
    TEST_REUSE_TAIL.set(None);
    assert_eq!(total, 8);
    assert_eq!(BUFFERS.load(Relaxed), 0);
}

/// A retry issued while growth is pending can supply every missing level
/// in either completion order. Read back the actual Metal subresources.
#[test]
fn queued_growth_retry_restores_fine_levels_after_failed_read() {
    let name = "queued_growth_retry_restores_fine_levels_after_failed_read";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0xF041_0012);
    // Same target or one more level, with the readback after each ordering.
    for (dxgi, first, retry_first) in [71, 98, 28].into_iter().flat_map(|f| {
        [(f, 2, false), (f, 2, true), (f, 3, false), (f, 3, true)]
    }) {
        let image = Image::new(dxgi, (256, 256), 1, 9, 0, random.next());
        let handle = hand_out(&image.range(Kind::InPlace, 5, None));
        let base = image.reads(handle, 5, 9);
        issued(handle);
        image.land(&base, &mut random);
        submit(m, |_| {});
        check(m, handle, &image, 5, "initial coarse levels");

        let grow = |level| {
            set_levels(handle, level);
            let reads = image.reads(handle, level, 5);
            issued(handle);
            reads
        };
        let failed = grow(first);
        let retry = grow(2);
        let mut finish = |is_retry| {
            if is_retry {
                image.land(&retry, &mut random);
            } else {
                for &(to, _, len) in &failed {
                    landed(destination(to, len), false);
                }
            }
        };
        finish(retry_first);
        assert!(reads_pending(handle));
        submit(m, |_| {});
        check(m, handle, &image, 5, "unchanged while one read is pending");
        finish(!retry_first);
        assert!(!reads_pending(handle));
        submit(m, |_| {});
        check(m, handle, &image, 2, name);
        release(handle);
        submit(m, |_| {});
        none_left(name);
    }
}

/// Reads that fail, a queue closed halfway (its requests dropped unrun), and
/// a handle released with its reads in flight: nothing is shown of them, no
/// buffer waits after, and what follows works.
#[test]
fn reads_that_never_land_leave_nothing_behind() {
    let name = "reads_that_never_land_leave_nothing_behind";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0xABCD_EF01_2345_6789);
    let image = Image::new(71, (256, 256), 1, 9, 0, 5);
    let handle = hand_out(&image.range(Kind::InPlace, 5, None));
    let reads = image.reads(handle, 5, 9);
    issued(handle);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    check(m, handle, &image, 5, name);
    // A growth whose read fails in its second half.
    set_levels(handle, 2);
    let reads = image.reads(handle, 2, 5);
    issued(handle);
    for &(to, _, len) in &reads {
        landed(destination(to, len / 2), true);
        assert!(reads_pending(handle));
        landed(destination(to + len / 2, len - len / 2), false);
    }
    assert!(!reads_pending(handle), "the change does not wait for ever");
    submit(m, |_| {});
    // Asked again after a drop: whole.
    set_levels(handle, 6);
    issued(handle);
    set_levels(handle, 1);
    let reads = image.reads(handle, 1, 6);
    issued(handle);
    image.land(&reads, &mut random);
    submit(m, |_| {});
    check(m, handle, &image, 1, "after a read that failed");
    // Released in flight, its bytes landing after.
    set_levels(handle, 0);
    let reads = image.reads(handle, 0, 1);
    issued(handle);
    let held: Vec<Destination> = reads.iter().map(|&(to, _, len)| destination(to, len)).collect();
    release(handle);
    for into in held {
        landed(into, true);
    }
    submit(m, |_| {});
    assert_eq!(BUFFERS.load(Relaxed), 0, "buffers waiting");
    none_left(name);
}

/// `VICTORY_MIP_GAP_REPAIR=1`: a growth that lost a read leaves the texture
/// before it shown, whole; the next one says which levels to read again, and
/// every level it shows is the image's.
#[test]
fn the_growth_after_a_failed_one_shows_every_level() {
    let name = "the_growth_after_a_failed_one_shows_every_level";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x1357_9BDF_0246_8ACE);
    for slices in [1, 3] {
        let image = Image::new(71, (256, 256), slices, 9, 0, 7);
        let handle = hand_out(&image.range(Kind::InPlace, 5, None));
        with_mips(|all| mip_record(all, handle).expect("the handle").gap.on = true);
        let reads = image.reads(handle, 5, 9);
        issued(handle);
        image.land(&reads, &mut random);
        submit(m, |_| {});
        check(m, handle, &image, 5, "at first");
        // The last slice's read fails.
        assert_eq!(set_levels(handle, 3), None);
        let reads = image.reads(handle, 3, 5);
        issued(handle);
        let (&(to, _, len), good) = reads.split_last().expect("a read a slice");
        image.land(good, &mut random);
        landed(destination(to, len), false);
        assert!(!reads_pending(handle));
        submit(m, |_| {});
        check(m, handle, &image, 5, "after the growth that failed");
        assert_eq!(set_levels(handle, 1), Some(5), "levels 3 and 4 are read again");
        let reads = image.reads(handle, 1, 5);
        issued(handle);
        image.land(&reads, &mut random);
        submit(m, |_| {});
        check(m, handle, &image, 1, "after the next growth");
        assert_eq!(set_levels(handle, 0), None);
        let reads = image.reads(handle, 0, 1);
        issued(handle);
        image.land(&reads, &mut random);
        submit(m, |_| {});
        check(m, handle, &image, 0, "nothing missing any more");
        release(handle);
        submit(m, |_| {});
    }
    none_left(name);
    assert_eq!(BUFFERS.load(Relaxed), 0);
}

/// A successful read from another shape of the same file entry cannot
/// be used before the first exchange. Check live, cached and slot-only
/// stand-ins, padding, and recovery by the real resource.
#[test]
fn a_pending_mip_does_not_borrow_another_shape() {
    let name = "a_pending_mip_does_not_borrow_another_shape";
    if !on() || std::env::var("VICTORY_METAL_MIP_KEEP").is_ok_and(|v| v.trim() == "0") {
        println!("SKIPPED {name}: needs mip slot identities and stand-ins");
        return;
    }
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0xbf12_f01d);
    let mut picture = Picture::new(m);
    let first = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let next = Image::new(28, (512, 512), 1, 10, 0x109, random.next());
    let content = Some(Content { path: 0xcef9_1301, index: 89 });
    let h = hand_out(&next.range(Kind::InPlace, 3, content));
    let reads = next.reads(h, 3, 10);
    issued(h);
    let sibling = hand_out(&first.range(Kind::Whole, 6, content));
    let older = first.reads(sibling, 6, 9);
    issued(sibling);
    first.land(&older, &mut random);
    submit(m, |_| {});
    let srv = [28, 4, 0x1688, 0, 3, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let stood = |handle, res: &[u32; 14]| mipcard::shown_and_ident(handle, true, Some((res, &srv))).2;
    let other = hand_out(&first.range(Kind::Whole, 6, content));
    let mut padded = first.desc;
    padded[1] = 0xfeed;
    padded[13] = 1;
    assert!(stood(other, &padded));
    assert!(!stood(h, &next.desc), "live sibling has a different shape");
    picture.view(&first, sibling, 6);
    submit(m, |s| picture.draw(s, false, 0));
    let before = picture.colours(0, name);
    assert_ne!(before, [[0; 4]; 2]);
    release(sibling);
    assert!(!stood(other, &next.desc), "weak preview has a different shape");
    release(other);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    picture.view(&next, h, 3);
    submit(m, |s| picture.draw(s, true, 0));
    let waiting = picture.colours(0, name);
    next.land(&reads, &mut random);
    submit(m, |s| picture.draw(s, false, 0));
    let restored = picture.colours(0, name);
    let texel = <[u8; 4]>::try_from(&next.level(3, 0)[..4]).unwrap();
    release(h);
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
    assert_eq!(waiting, [[0; 4]; 2], "slot retained a different shape");
    assert_eq!(restored, [texel; 2]);
}

/// A compatible stand-in can reach a slot after hand-out. Losing its
/// original handle and store entry must not erase the slot's own hold.
#[test]
fn a_failed_chain_keeps_its_bound_sibling_after_the_owner_leaves() {
    let name = "a_failed_chain_keeps_its_bound_sibling_after_the_owner_leaves";
    if !on() || std::env::var("VICTORY_METAL_MIP_KEEP").is_ok_and(|v| v.trim() == "0") {
        println!("SKIPPED {name}: needs mip slot identities and stand-ins");
        return;
    }
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x619e_f72a);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let texel = |level| <[u8; 4]>::try_from(&image.level(level, 0)[..4]).unwrap();
    let content = Some(Content { path: 0x5d20_d901, index: 83 });

    // There is no weak preview at the time of the first request.
    let h = hand_out(&image.range(Kind::InPlace, 3, content));
    with_mips(|m| mip_record(m, h).unwrap().gap.on = true);
    let missing = image.reads(h, 3, 9);
    issued(h);
    let sibling = hand_out(&image.range(Kind::Whole, 6, content));
    let coarse = image.reads(sibling, 6, 9);
    issued(sibling);
    image.land(&coarse, &mut random);
    submit(m, |_| {});
    picture.view(&image, h, 3);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(6); 2], "initial stand-in");

    let previous = Arc::downgrade(&mipcard::shown_and_ident(sibling, false, None).0.unwrap());
    release(sibling);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    for &(to, _, len) in &missing {
        landed(destination(to, len), false);
    }
    submit(m, |s| picture.draw(s, true, 0));
    let after = picture.colours(0, name);
    with_mips(|m| {
        let r = mip_record(m, h).unwrap();
        assert!(!r.shown_whole && r.gap.short && r.shown_name.is_none());
    });
    {
        let old = previous.upgrade().expect("only the slot still owns the prior image");
        let srv = [28, 4, 0x1688, 0, 3, 6, 0, 0, 0, 0, h as u32, (h >> 32) as u32, 0, 0, 0, 0];
        let pick = |res: &[u32; 14], view: &[u32; 16]| {
            mipcard::shown_in_slot(h, true, Some((res, view)), |_| Some(&old)).2
        };
        assert!(pick(&image.desc, &srv));
        let mut changed = image.desc;
        changed[4] *= 2;
        assert!(!pick(&changed, &srv));
        for (word, value) in [(0, 71), (1, 5), (2, 0x1924), (4, 7), (5, 1), (6, 1), (7, 1)] {
            let mut bad = srv;
            bad[word] = value;
            assert!(!pick(&image.desc, &bad));
        }
        let unavailable = |_: u64| -> Option<&'static Arc<MetalTexture>> { panic!("unexpected slot lookup") };
        assert!(!mipcard::shown_in_slot(h, true, None, unavailable).2);
        assert!(!mipcard::shown_in_slot(h, false, Some((&image.desc, &srv)), unavailable).2);
    }
    assert_eq!(set_levels(h, 1), Some(9));
    let retry = image.reads(h, 1, 9);
    issued(h);
    picture.view(&image, h, 1);
    submit(m, |s| picture.draw(s, false, 0));
    let during = picture.colours(0, name);
    image.land(&retry, &mut random);
    submit(m, |s| picture.draw(s, true, 0));
    let restored = picture.colours(0, name);

    // Same dimensions, same slot, different asset. A prior binding cannot
    // be carried forward by geometry alone, including on a fresh write.
    let other = hand_out(&image.range(Kind::InPlace, 3, Some(Content { path: 0x5d20_d901, index: 84 })));
    let failed = image.reads(other, 3, 9);
    issued(other);
    for &(to, _, len) in &failed {
        landed(destination(to, len), false);
    }
    submit(m, |_| {});
    picture.view(&image, other, 3);
    submit(m, |_| {});
    let expected = mipcard::shown_and_ident(other, false, None).0.unwrap().resource_id;
    assert_eq!(picture.heap.glass_slot(SLOT), Some(expected));
    release(other);
    release(h);
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
    assert_eq!(after, [texel(6); 2], "failed read replaced the slot's complete image");
    assert_eq!(during, [texel(6); 2], "lost the old image on rebinding");
    assert_eq!(restored, [texel(1); 2], "the successful retry must still win");
}

/// When a named texture already has a complete level set on another
/// handle, a missing first read must not displace it with unfilled levels.
/// The failed change stays visible to the retry logic on its own handle.
#[test]
fn a_missing_first_chain_cannot_replace_a_compatible_complete_view() {
    let name = "a_missing_first_chain_cannot_replace_a_compatible_complete_view";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x7105_6acf);
    let mut picture = Picture::new(m);
    let image = Image::new(28, (256, 256), 1, 9, 0x109, random.next());
    let texel = |level| <[u8; 4]>::try_from(&image.level(level, 0)[..4]).unwrap();
    let content = Some(Content { path: 0xcea0_0202, index: 21 });
    let old = hand_out(&image.range(Kind::Whole, 6, content));
    let coarse = image.reads(old, 6, 9);
    issued(old);
    image.land(&coarse, &mut random);
    submit(m, |_| {});
    let new = hand_out(&image.range(Kind::InPlace, 3, content));
    with_mips(|m| mip_record(m, new).unwrap().gap.on = true);
    let missing = image.reads(new, 3, 9);
    issued(new);
    picture.view(&image, new, 3);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(6); 2], "complete stand-in before the failure");
    for &(to, _, len) in &missing {
        landed(destination(to, len), false);
    }
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texel(6); 2], "no hole at the exchange");
    let srv = [28, 4, 0x1688, 0, 3, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let pick = |h: u64, res: &[u32; 14], view: &[u32; 16]| mipcard::shown_and_ident(h, true, Some((res, view)));
    assert!(pick(new, &image.desc, &srv).2);
    assert!(!mipcard::shown_and_ident(new, false, Some((&image.desc, &srv))).2);
    assert!(!mipcard::shown_and_ident(new, true, None).2);
    let mut different = image.desc;
    different[4] *= 2;
    assert!(!pick(new, &different, &srv).2);
    for (word, value) in [(0, 71), (1, 5), (2, 0x1924), (4, u32::MAX), (5, 1), (6, 1), (7, 1)] {
        let mut bad = srv;
        bad[word] = value;
        assert!(!pick(new, &image.desc, &bad).2);
    }
    // A third handle must still find the first one rather than the partial one.
    let third = hand_out(&image.range(Kind::Whole, 2, content));
    let other = pick(third, &image.desc, &srv).0.unwrap();
    assert_eq!(other.drop, 6);
    drop(other);
    release(third);
    with_mips(|m| {
        let r = mip_record(m, new).unwrap();
        assert!(!r.shown_whole && r.gap.short && r.shown_name.is_none());
    });
    assert_eq!(set_levels(new, 1), Some(9), "the full span still needs to be read");
    let retry = image.reads(new, 1, 9);
    issued(new);
    picture.view(&image, new, 1);
    submit(m, |s| picture.draw(s, false, 0));
    assert_eq!(picture.colours(0, name), [texel(6); 2], "stand-in until retry completes");
    image.land(&retry, &mut random);
    submit(m, |s| picture.draw(s, true, 0));
    assert_eq!(picture.colours(0, name), [texel(1); 2], "recovered fine levels");
    assert!(!pick(new, &image.desc, &srv).2);
    check(m, new, &image, 1, name);
    check(m, old, &image, 6, name);
    release(new);
    release(old);
    drop(picture);
    with_mips(|m| while m.store.drop_oldest(0).is_some() {});
    none_left(name);
}

/// A drop allocates at the drain. By then the next change may already
/// have staged its own new levels and queued a copy from the drop.
#[test]
fn late_mip_allocation_failure_keeps_the_last_good_chain() {
    let name = "late_mip_allocation_failure_keeps_the_last_good_chain";
    let Some((m, _one)) = bridge(name) else { return };
    let mut random = Random(0x20ac_5b31);
    for dependent_changes in 0..=2 {
        let image = Image::new(71, (256, 128), 1, 9, 0x109, random.next());
        let h = hand_out(&image.range(Kind::InPlace, 3, None));
        with_mips(|all| mip_record(all, h).unwrap().gap.on = true);
        let pending = || with_mips(|all| mip_record(all, h).unwrap().shown.as_ref().unwrap().2.clone());
        let reads = image.reads(h, 3, 9);
        issued(h);
        image.land(&reads, &mut random);
        submit(m, |_| {});
        check(m, h, &image, 3, "initial complete chain");

        let held = hold();
        assert_eq!(set_levels(h, 5), None);
        issued(h);
        let mut chain = vec![pending()];
        if dependent_changes >= 1 {
            assert_eq!(set_levels(h, 2), None);
            let reads = image.reads(h, 2, 5);
            issued(h);
            image.land(&reads, &mut random);
            chain.push(pending());
        }
        if dependent_changes == 2 {
            assert_eq!(set_levels(h, 4), None);
            issued(h);
            chain.push(pending());
        }
        // Simulate a refusal after every virtual exchange was accepted.
        chain[0].refuse_for_test();
        submit_held(m, held, |_| {});
        for failed in chain {
            assert!(failed.unmade());
            assert!(!failed.recorded.load(Ordering::Acquire));
        }
        check(m, h, &image, 3, "failed drop and all dependents stay out of the registry");

        assert_eq!(set_levels(h, 1), Some(9), "no failed chain supplies retained levels");
        let reads = image.reads(h, 1, 9);
        issued(h);
        image.land(&reads, &mut random);
        submit(m, |_| {});
        check(m, h, &image, 1, "first valid exchange after the failure");
        release(h);
        submit(m, |_| {});
    }
    none_left(name);
    assert_eq!(BUFFERS.load(Relaxed), 0);
}

/// Random growths and drops of many handles on several threads, their reads
/// landing on others, with submissions of several threads beside: every
/// handle ends with the image's levels, and nothing is left.
#[test]
fn ten_thousand_changes_on_several_threads_end_right() {
    let name = "ten_thousand_changes_on_several_threads_end_right";
    let Some((m, _one)) = bridge(name) else { return };
    let images: Vec<Image> = [(71, 1), (83, 1), (28, 1), (98, 2)]
        .iter()
        .enumerate()
        .map(|(k, &(dxgi, slices))| Image::new(dxgi, (128, 128), slices, 8, 0x109, 1000 + k as u64))
        .collect();
    type Job = (usize, Vec<(usize, usize, usize)>);
    let (send, receive) = std::sync::mpsc::channel::<Job>();
    let receive = Mutex::new(receive);
    let running = std::sync::atomic::AtomicBool::new(true);
    // (Also where this thread panics, or the scope would wait for ever.)
    struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(false, Relaxed);
        }
    }
    let ended: Mutex<Vec<(u64, usize, u32)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for k in 0..3 {
            let (images, receive) = (&images, &receive);
            s.spawn(move || {
                let mut random = Random(0x77 + k);
                loop {
                    let job = receive.lock().unwrap().recv();
                    let Ok((image, reads)) = job else { break };
                    images[image].land(&reads, &mut random);
                }
            });
        }
        for _ in 0..2 {
            s.spawn(|| {
                let queue = crate::queue::for_test();
                while running.load(Relaxed) {
                    crate::metal::queue::execute(queue, &[]);
                }
            });
        }
        let streams: Vec<_> = (0..4u64)
            .map(|t| {
                let (images, ended, send) = (&images, &ended, send.clone());
                s.spawn(move || {
                    let mut random = Random(0x1001 * (t + 1));
                    let mut handles: Vec<Option<(u64, usize, u32)>> = vec![None; 16];
                    for step in 0..2500 {
                        let k = random.below(handles.len());
                        let to = random.below(7) as u32;
                        match handles[k] {
                            None => {
                                let image = random.below(images.len());
                                let handle = hand_out(&images[image].range(Kind::InPlace, to, None));
                                let reads = images[image].reads(handle, to, 8);
                                issued(handle);
                                send.send((image, reads)).unwrap();
                                handles[k] = Some((handle, image, to));
                            }
                            Some((handle, ..)) if step < 2400 && random.below(10) == 0 => {
                                release(handle);
                                handles[k] = None;
                            }
                            Some((handle, image, from)) => {
                                set_levels(handle, to);
                                let reads = images[image].reads(handle, to, from.max(to));
                                issued(handle);
                                send.send((image, reads)).unwrap();
                                handles[k] = Some((handle, image, to));
                            }
                        }
                    }
                    ended.lock().unwrap().extend(handles.into_iter().flatten());
                })
            })
            .collect();
        drop(send);
        let _stop = Stop(&running);
        for t in streams {
            t.join().unwrap();
        }
        let until = Instant::now() + Duration::from_secs(30);
        while BUFFERS.load(Relaxed) != 0 || super::pending() {
            assert!(Instant::now() < until, "{} buffers wait", BUFFERS.load(Relaxed));
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    submit(m, |_| {});
    let ended = ended.into_inner().unwrap();
    assert!(ended.len() > 20);
    for &(handle, image, first) in &ended {
        check(m, handle, &images[image], first, name);
        release(handle);
    }
    none_left(name);
    assert_eq!(m.errors(), 0);
}
