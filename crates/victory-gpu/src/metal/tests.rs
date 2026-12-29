//! Tests of the Metal bridge, run under Wine with the bridge on the paths
//! (VICTORY_METAL_DLL, WINEDLLPATH, VICTORY_MSC_LIB; the Wine test runner sets
//! them when the bridge is built). Without it each test prints SKIPPED and
//! passes.

use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::*;

fn bridge(test: &str) -> Option<&'static Metal> {
    let m = metal();
    if m.is_none() {
        println!("SKIPPED {test}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
    }
    m
}

/// Committed memory of our own, 64 KiB aligned as title memory is.
struct Memory {
    at: *mut u8,
    len: usize,
}

impl Memory {
    fn new(len: usize) -> Memory {
        // SAFETY: a plain allocation of fresh pages.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!at.is_null());
        Memory { at: at.cast(), len }
    }

    fn bytes(&self) -> &mut [u8] {
        // SAFETY: our committed pages; tests read them only when the GPU is done.
        unsafe { std::slice::from_raw_parts_mut(self.at, self.len) }
    }

    fn words(&self) -> &mut [u32] {
        // SAFETY: as `bytes`; the allocation is page-aligned.
        unsafe { std::slice::from_raw_parts_mut(self.at.cast(), self.len / 4) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: our allocation, no longer used.
        unsafe { VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
    }
}

#[test]
fn wrapped_memory_is_filled_then_copied_by_the_gpu_in_order() {
    let Some(m) = bridge("wrapped_memory_is_filled_then_copied_by_the_gpu_in_order") else { return };
    let memory = Memory::new(1 << 20);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    let mut s = Stream::default();
    s.fill(w.handle, 0x1_0000, 0x1_0000, 0xab);
    s.barrier();
    s.copy((w.handle, 0x1_0000), (w.handle, 0x4_0000), 0x100);
    let serial = m.submit(&mut s).expect("submit");
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    let b = memory.bytes();
    assert!(b[0x1_0000..0x2_0000].iter().all(|&x| x == 0xab));
    assert!(b[0x4_0000..0x4_0100].iter().all(|&x| x == 0xab), "the copy ran before the fill");
    assert_eq!((b[0xffff], b[0x2_0000], b[0x4_0100]), (0, 0, 0));
    assert_eq!(m.errors(), 0);
    m.release(w.handle);
}

/// `VICTORY_METAL_SKIP_DISPATCH`: the dispatches of a pipeline the bridge was
/// told to leave out do not run, direct or from a buffer; those of another
/// pipeline of the same program beside them do, and what stands behind them
/// in the stream too. (count-test.hlsl adds the groups that ran to the first
/// word of a page. With `VICTORY_METAL_AB=skip` in the shell's environment:
/// the first half, where they all run.)
#[cfg(victory_dxc_metal)]
#[test]
fn dispatches_left_out_do_not_run_and_their_neighbours_do() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "dispatches_left_out_do_not_run_and_their_neighbours_do";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Uav, register: 0, space: 0, visibility: Visibility::All }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let container = with_root_signature(COUNT, &layout.serialize()).expect("container");
    let made = || m.compute_pipeline(&container);
    let (kept, left) = match (made(), made()) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        (a, b) => panic!("pipelines: {:?} {:?}", a.err(), b.err()),
    };
    assert_ne!(kept.handle, left.handle);
    m.skip_dispatches(left.handle);
    let runs = !std::env::var("VICTORY_METAL_AB").is_ok_and(|v| v == "skip");
    let memory = Memory::new(1 << 20);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    const PAGE: usize = 0x1_0000;
    let at = |k: usize| (k * PAGE) as u64;
    // Records of indirect dispatches in page 8: (groups, 1, 1), 16 bytes each.
    let records = |words: &mut [u32], groups: &[u32]| {
        for (i, g) in groups.iter().enumerate() {
            words[8 * PAGE / 4 + 4 * i..][..4].copy_from_slice(&[*g, 1, 1, 0]);
        }
    };
    let words = memory.words();
    words.fill(0);
    records(words, &[3, 4, 5]);
    let mut s = Stream::default();
    let direct = |s: &mut Stream, p: &ComputePipeline, page: usize, groups: u32| {
        s.dispatch(p.handle, p.threads, (0, 0), &(w.gpu + at(page)).to_le_bytes(), [groups, 1, 1]);
    };
    let from_buffer = |s: &mut Stream, p: &ComputePipeline, page: usize, record: u64| {
        let arguments = (w.gpu + at(page)).to_le_bytes();
        let what = stream::Indirect::Dispatch { pipeline: p.handle, threads: p.threads, heaps: (0, 0), arguments: &arguments };
        s.indirect(what, (w.handle, at(8) + 16 * record), 16, 1, None, 1 << 20);
    };
    // Kept and left in turns, with and without barriers between; into pages of their own.
    direct(&mut s, &kept, 0, 2);
    direct(&mut s, &left, 1, 6);
    s.barrier();
    direct(&mut s, &left, 1, 6);
    direct(&mut s, &kept, 0, 7);
    s.barrier();
    from_buffer(&mut s, &kept, 2, 0);
    from_buffer(&mut s, &left, 3, 1);
    from_buffer(&mut s, &kept, 2, 2);
    s.barrier();
    from_buffer(&mut s, &left, 3, 1);
    s.barrier();
    direct(&mut s, &kept, 4, 1);
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    let words = memory.words();
    let counted = [0, 1, 2, 3, 4].map(|page| words[page * PAGE / 4]);
    let all = [9, 12, 8, 8, 1];
    assert_eq!(counted, if runs { [9, 0, 8, 0, 1] } else { all }, "{name}: groups counted by page");
    for p in [kept, left] {
        m.release(p.handle);
    }
    m.release(w.handle);
}

/// `VICTORY_METAL_COPIES_IN_COMPUTE=1`: copies beside dispatches land as a
/// blit encoder's do: after the work before them, before the work behind, and
/// in their order where one reads what another wrote. Sizes a kernel does not
/// take go the old way. The same without the switch: run the suite both
/// ways. (count-test.hlsl adds the groups that ran to the first word of a
/// page.)
#[cfg(victory_dxc_metal)]
#[test]
fn copies_beside_dispatches_land_in_order() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "copies_beside_dispatches_land_in_order";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Uav, register: 0, space: 0, visibility: Visibility::All }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let container = with_root_signature(COUNT, &layout.serialize()).expect("container");
    let pipeline = match m.compute_pipeline(&container) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let memory = Memory::new(1 << 20);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    const PAGE: usize = 0x1_0000;
    let at = |k: usize| (k * PAGE) as u64;
    for round in 0..60usize {
        let words = memory.words();
        words.fill(0);
        let n = 4 + (round * 377) % (PAGE / 4 - 8);
        for (i, x) in words[1..PAGE / 4].iter_mut().enumerate() {
            *x = (round * 1000 + i) as u32;
        }
        let bytes = 4 * n as u64;
        let (first, then) = (1 + round as u32 % 50, 2 + round as u32 % 7);
        let count = |s: &mut Stream, page: usize, groups: u32| {
            s.dispatch(pipeline.handle, pipeline.threads, (0, 0), &(w.gpu + at(page)).to_le_bytes(), [groups, 1, 1]);
        };
        let mut s = Stream::default();
        // Counted into page 0; that to 1 and 1 to 2 with no barrier between,
        // and 0 to 3 beside them; counted into 2; that to 4 by a size for a
        // blit encoder, and counted again behind it.
        count(&mut s, 0, first);
        s.barrier();
        s.copy((w.handle, at(0)), (w.handle, at(1)), bytes);
        s.copy((w.handle, at(1)), (w.handle, at(2)), bytes);
        s.copy((w.handle, at(0)), (w.handle, at(3)), bytes);
        // Again behind the title's own barriers: 3 to 5, 5 to 6.
        s.barrier();
        s.copy((w.handle, at(3)), (w.handle, at(5)), bytes);
        s.barrier();
        s.copy((w.handle, at(5)), (w.handle, at(6)), bytes);
        s.barrier();
        count(&mut s, 2, then);
        s.barrier();
        s.copy((w.handle, at(2)), (w.handle, at(4)), bytes - 2);
        s.barrier();
        count(&mut s, 4, 1);
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let words = memory.words();
        let of = |page: usize, i: usize| words[page * PAGE / 4 + i];
        assert_eq!([0, 1, 2, 3, 4].map(|p| of(p, 0)), [first, first, first + then, first, first + then + 1], "round {round}: the counts");
        for i in 1..n {
            let x = of(0, i);
            assert_eq!([1, 2, 3, 5, 6].map(|p| of(p, i)), [x; 5], "round {round}, word {i}");
            if i + 1 < n {
                assert_eq!(of(4, i), x, "round {round}, word {i}, by the odd copy");
            }
        }
        assert_eq!([1, 2, 3, 4, 5, 6].map(|p| of(p, n)), [0; 6], "round {round}: no more than asked");
    }
    m.release(w.handle);
    m.release(pipeline.handle);
}

/// The light estimate's cells and points are the bridge's, one set a process:
/// its tests run one at a time.
static LIGHT_ESTIMATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `VICTORY_METAL_LIGHT_EVERY=2`: the light estimate shows each frame's light
/// without the switch; with it every second frame shows the light of the one
/// before, never of an older one, and not where the near plane changed. The
/// radiance is one colour a frame, over a flat depth; the passes mix in no
/// mean and no floor, so that what they write is what was gathered. (Run the
/// suite both ways, and with `VICTORY_METAL_AMBIENT_OPT=depth`.)
#[test]
fn the_light_estimate_is_gathered_every_frame_or_every_second() {
    use crate::ambient_estimate_set::{CX, CY, PX, PY, Pass, constants};
    let name = "the_light_estimate_is_gathered_every_frame_or_every_second";
    let Some(m) = bridge(name) else { return };
    let _one = LIGHT_ESTIMATE.lock().unwrap_or_else(|e| e.into_inner());
    let every_second = std::env::var("VICTORY_METAL_LIGHT_EVERY").is_ok_and(|v| v == "2");
    let texture = |r| crate::metal::texture::texture(r).expect("a texture");
    let radiance = texture(crate::resource::test_target(64, 64, 26));
    let depth = texture(crate::resource::test_texture_depth(64, 64));
    let light = texture(crate::resource::test_texture_written(64, 64, 42));
    let out = m.new_buffer(65536).expect("readback");
    let colour = |k: usize| std::array::from_fn::<f32, 4, _>(|c| if c == k || c == 3 { 1.0 } else { 0.0 });
    // The frames' colours and near planes, the presents before each (two: one
    // without an estimate between; none: a second estimate of one frame), and
    // what each shows: without the switch its own; with it, where it is left
    // out, the frame's before.
    let frames = [
        (0, 0.1f32, 1),
        (1, 0.1, 1),
        (2, 0.1, 1),
        (0, 0.1, 1),
        (1, 0.1, 1),
        (2, 0.2, 1),
        (0, 0.2, 1),
        (1, 0.2, 1),
        (2, 0.2, 2),
        (0, 0.2, 0),
        (1, 0.2, 1),
    ];
    let left_out = [1, 3, 6, 10];
    for (k, &(own, near, presents)) in frames.iter().enumerate() {
        for _ in 0..presents {
            // (No window here: the bridge counts it and returns.)
            let mut shown = PresentArgs::default();
            // SAFETY: the entry's struct.
            unsafe { m.bridge.call(Call::Present, &mut shown) };
        }
        let given = Pass {
            level: 1.0,
            shade: [0.0, 0.6, near, 0.5],
            follow: 1.0,
            most: 0.0,
            size: [64, 64],
            flat: false,
            air: 0.0,
            slices: 0,
            jump: 0.0,
            fresh: 0.0,
            dt: 0.0,
            held: 0.0,
            mix: [0.0, 0.0, 0.0, 10.0],
            sky: [0.0, 0.0, 1.0],
            floor: [0.0; 3],
            sky_size: [0, 0],
            reflect_least: 0.0,
        };
        let bytes: Vec<u8> = constants(&given).into_iter().flat_map(u32::to_le_bytes).collect();
        let cleared = |handle| stream::Attachment { texture: handle, level: 0, slice: 0, load: 1, store: 0 };
        let mut s = Stream::default();
        s.pass(&[(cleared(radiance.handle), colour(own))], Some((cleared(depth.handle), 0.02)), None, (64, 64), 1, 1);
        s.end_pass();
        s.ambient(0, 0, radiance.handle, 0, [CX / 8, CY / 4, 1], &bytes);
        s.ambient(1, 0, 0, 0, [1, 1, 1], &bytes);
        s.ambient(2, 0, depth.handle, 0, [CX / 8, CY / 4, 1], &bytes);
        s.ambient(3, 0, depth.handle, 0, [PX / 8, PY / 2, 1], &bytes);
        s.ambient(4, light.handle, depth.handle, 0, [8, 8, 1], &bytes);
        s.barrier();
        s.download(light.handle, 0, 0, [0; 3], [64, 64, 1], out.handle, 0, 256, 256 * 64);
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        // SAFETY: the GPU is done; 64 rows of 64 texels.
        let texels = unsafe { std::slice::from_raw_parts(out.cpu as *const u32, 64 * 64) };
        let shown = if every_second && left_out.contains(&k) { frames[k - 1].0 } else { own };
        for &t in [texels[0], texels[32 * 64 + 32], texels[64 * 64 - 1]].iter() {
            let c = [t & 511, t >> 9 & 511, t >> 18 & 511];
            let most = (0..3).max_by_key(|&i| c[i]).unwrap();
            assert!(c[most] > 100 && (0..3).all(|i| i == most || c[i] < 8), "frame {k}: one colour, {c:?}");
            assert_eq!(most, shown, "frame {k}, every second {every_second}: {c:?}");
        }
    }
    m.release(out.handle);
}

/// A thin beam before a sky, dark before the bright and bright before the
/// dark, moved by a texel or three a frame, through the bridge's own kernels
/// at the game's sizes: how far the light on it and beside it jumps from one
/// frame to the next, and how bright the picture's light is on the whole. With
/// `VICTORY_AMBIENT_LAYERS` the light holds still; without it, or with every
/// keeping's depth another frame's (`OTHER_DEPTH=1`), it jumps: then the test
/// only says so, and with `LAYERS_WANTED=1` it fails. Beams thinner than a
/// point's tile are held to a bound of their own, with
/// `VICTORY_AMBIENT_POINTS=1` too.
#[test]
fn a_thin_beams_light_holds_still_with_two_layers() {
    use crate::ambient_estimate_set::{CX, CY, MIX, PX, PY, Pass, constants, layers, mark, reference};
    use reference::Beam;
    let name = "a_thin_beams_light_holds_still_with_two_layers";
    let Some(m) = bridge(name) else { return };
    let _one = LIGHT_ESTIMATE.lock().unwrap_or_else(|e| e.into_inner());
    let var = |name: &str| std::env::var(name).ok();
    let set = |name: &str| var(name).as_deref() == Some("1");
    let layered = layers(var("VICTORY_AMBIENT_LAYERS").as_deref());
    let (other, wanted) = (set("OTHER_DEPTH"), set("LAYERS_WANTED") || (layered.is_some() && !set("OTHER_DEPTH")));
    const SIZE: [u32; 2] = Beam::SIZE;
    const HALF: [u32; 2] = Beam::HALF;
    const ROW: u64 = 6656;
    let texture = |size: [u32; 2], format| crate::metal::texture::texture(crate::resource::test_texture_written(size[0].into(), size[1], format)).expect("a texture");
    let (radiance, depth, light) = (texture(HALF, 2), texture(SIZE, 41), texture(SIZE, 42));
    let colours = m.new_buffer((HALF[0] * HALF[1] * 16) as usize).expect("a buffer");
    let (depths, out) = (m.new_buffer(ROW as usize * 936).expect("a buffer"), m.new_buffer(ROW as usize * 936).expect("a buffer"));
    let mut serials = 0u64;
    let mut frame = |beam: &Beam| -> (Vec<u32>, f64) {
        let (depth_at, light_at) = (beam.depth(), beam.light());
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                // SAFETY: the GPU is idle; inside the buffer.
                unsafe { (depths.cpu as *mut f32).add((y * SIZE[0] + x) as usize).write(depth_at(x, y)) };
            }
        }
        for y in 0..HALF[1] {
            for x in 0..HALF[0] {
                let [r, g, b] = light_at(x, y);
                // SAFETY: as above.
                unsafe { (colours.cpu as *mut [f32; 4]).add((y * HALF[0] + x) as usize).write([r, g, b, 1.0]) };
            }
        }
        serials += 1;
        let given = Pass {
            level: 1.0,
            shade: [0.0, 0.6, 0.1, 0.45],
            follow: 1.0,
            most: 0.0,
            size: SIZE,
            flat: false,
            air: 0.0,
            slices: 0,
            jump: 0.0,
            fresh: 0.0,
            dt: 0.03,
            held: 0.5,
            mix: MIX,
            sky: [0.0, 0.0, 1.0],
            floor: [0.0; 3],
            sky_size: [0, 0],
            reflect_least: 0.0,
        };
        let bytes = |size, slices| -> Vec<u8> { constants(&Pass { size, slices, ..given }).into_iter().flat_map(u32::to_le_bytes).collect() };
        // The title's order: the raising with this frame's depth and the
        // light kept in the frame before, then this frame's keeping.
        let mut s = Stream::default();
        s.upload(depths.handle, 0, ROW, ROW * 936, depth.handle, 0, 0, [0; 3], [SIZE[0], SIZE[1], 1]);
        s.upload(colours.handle, 0, 16 * 832, 16 * 832 * 468, radiance.handle, 0, 0, [0; 3], [HALF[0], HALF[1], 1]);
        s.barrier();
        let own = mark(serials);
        s.ambient(2, 0, depth.handle, 0, [CX / 8, CY / 4, 1], &bytes(SIZE, own));
        s.ambient(3, 0, depth.handle, 0, [PX / 8, PY / 2, 1], &bytes(SIZE, 0));
        s.ambient(4, light.handle, depth.handle, 0, [208, 117, 1], &bytes(SIZE, 0));
        s.ambient(0, 0, radiance.handle, 0, [CX / 8, CY / 4, 1], &bytes(HALF, if other { mark(serials + 9) } else { own }));
        s.ambient(1, 0, radiance.handle, 0, [1, 1, 1], &bytes(HALF, 0));
        s.barrier();
        s.download(light.handle, 0, 0, [0; 3], [SIZE[0], SIZE[1], 1], out.handle, 0, ROW, ROW * 936);
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        // SAFETY: the GPU is done; 936 rows of 1664 texels.
        let got = unsafe { std::slice::from_raw_parts(out.cpu as *const u32, (SIZE[0] * SIZE[1]) as usize) }.to_vec();
        let all: f64 = got.iter().map(|&t| f64::from(reference::luma(reference::unpack(t)))).sum();
        let mean = all / got.len() as f64;
        (got, mean)
    };
    // (A point of the light's grid is 10.4 texels wide here. A beam thinner than that has a light of its own with
    // `VICTORY_AMBIENT_POINTS` alone: without it these jump by several times, and are only told.)
    let edges = set("VICTORY_AMBIENT_POINTS");
    let mut worst = 0.0f32;
    let mut thin = 0.0f32;
    for (bright, high, step) in [(false, 16, 1), (false, 16, 3), (false, 32, 1), (false, 32, 3), (false, 48, 3), (true, 16, 3), (true, 32, 3), (false, 5, 1), (false, 5, 3), (false, 8, 1), (false, 8, 3),
        (false, 6, 2), (false, 10, 2), (true, 5, 3), (true, 8, 1)] {
        // (Two frames before the first that counts: its cells are of the beam's.)
        let (mut last, mut most, mut means): (Option<Vec<f32>>, f32, Vec<f64>) = (None, 0.0, Vec::new());
        let mut on_it = Vec::new();
        let mut peak = (0, 0, 0.0, 0.0);
        for i in 0..26u32 {
            let top = 280 + i * step;
            let (got, mean) = frame(&Beam { top, high, bright });
            if i < 2 {
                continue;
            }
            // Along the beam's middle, before the wall and before the sky;
            // above it and below; and on the floor.
            let on = top + high / 2;
            let lit: Vec<f32> = [(200, on), (416, on), (600, on), (800, on), (914, on), (1200, on), (1500, on), (200, top - 14), (200, top + high + 40), (914, top - 14), (400, 800)]
                .iter()
                .map(|&(x, y): &(u32, u32)| reference::unpack(got[(y * SIZE[0] + x) as usize])[0])
                .collect();
            on_it.push(lit[..7].iter().sum::<f32>() / 7.0);
            assert!(lit.iter().all(|v| v.is_finite() && *v > 0.0), "{lit:?}");
            if let Some(last) = &last {
                for (index, (&a, &b)) in lit.iter().zip(last).enumerate() {
                    let change = (a / b - 1.0).abs();
                    if change > most {
                        most = change;
                        peak = (i, index, b, a);
                    }
                }
            }
            last = Some(lit);
            means.push(mean);
        }
        let mean = means.iter().sum::<f64>() / means.len() as f64;
        let (lo, hi) = means.iter().fold((f64::MAX, 0.0f64), |(lo, hi), &b| (lo.min(b), hi.max(b)));
        let on_it = on_it.iter().sum::<f32>() / on_it.len() as f32;
        println!("{name}: layers {layered:?}, another frame's depth {other}: bright {bright}, a beam of {high}, {step} a frame: the light on it and beside it jumps by {:.1} % at most; peak {peak:?}; on it {on_it:.3}; the picture's light {mean:.4} ({lo:.4} to {hi:.4})", most * 100.0);
        if high < 16 { thin = thin.max(most) } else { worst = worst.max(most) }
    }
    println!("{name}: points at edges {edges}: beams thinner than a point's tile jump by {:.1} % at most", thin * 100.0);
    if wanted && edges {
        // In the full 64 x 36 path, a same-depth corner with almost no
        // weight once let a five-pixel beam jump by more than 120%.
        let limit = if layered == Some([64, 36]) { 0.08 } else { 1.5 };
        assert!(thin < limit, "the light on a thin beam or beside it jumps by {thin}");
    }
    if wanted {
        assert!(worst < 0.27, "the light on the beam or beside it jumps by {worst}");
    }
    for b in [colours, depths, out] {
        m.release(b.handle);
    }
}

/// Title memory the write watch guards is read-only when it is wrapped;
/// Metal then maps it read-only for the GPU and drops its stores without
/// an error. The backend's wraps open such pages meanwhile
/// (`memory::wrap_writable`): the GPU's fill lands.
#[test]
fn gpu_writes_land_in_memory_read_only_when_wrapped() {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let Some(m) = bridge("gpu_writes_land_in_memory_read_only_when_wrapped") else { return };
    let memory = Memory::new(1 << 16);
    let mut old = 0;
    // SAFETY: ours.
    assert_ne!(unsafe { VirtualProtect(memory.at.cast(), memory.len, PAGE_READONLY, &mut old) }, 0);
    memory::wrap(memory.at as usize, memory.len);
    let place = memory::translate(memory.at as u64, 4096).expect("wrapped");
    let mut s = Stream::default();
    s.fill(place.handle, 0, 4096, 0xab);
    let serial = m.submit(&mut s).expect("submit");
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0);
    let b = memory.bytes();
    assert!(b[..4096].iter().all(|&x| x == 0xab), "the GPU's fill was dropped: {:x?}", &b[..8]);
    memory::unwrap(memory.at as usize, 0);
    // SAFETY: ours; writable again for its drop.
    unsafe { VirtualProtect(memory.at.cast(), memory.len, old, &mut old) };
}

#[test]
fn the_completion_word_moves_with_no_wait() {
    let Some(m) = bridge("the_completion_word_moves_with_no_wait") else { return };
    let memory = Memory::new(1 << 16);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    let mut s = Stream::default();
    s.fill(w.handle, 0, 4096, 1);
    let serial = m.submit(&mut s).expect("submit");
    let start = Instant::now();
    while m.completed() < serial {
        assert!(start.elapsed() < Duration::from_secs(5), "the completion word stayed at {}", m.completed());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(memory.bytes()[4095], 1);
    m.release(w.handle);
}

/// binding-test.hlsl: VIctory's host binding contract (user data at b0,
/// root views in space 1, the space-2 tables, a static sampler, both heaps
/// directly indexed), compiled by the build script's DXC.
#[cfg(victory_dxc_metal)]
const BINDING: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-binding.dxil"));

/// The converter runtime's heap entry: GPU address, texture view id, metadata.
#[cfg(victory_dxc_metal)]
#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    gpu: u64,
    view: u64,
    metadata: u64,
}

#[cfg(victory_dxc_metal)]
#[test]
fn the_binding_contract_runs_on_metal_through_the_converter() {
    let name = "the_binding_contract_runs_on_metal_through_the_converter";
    let Some(m) = bridge(name) else { return };
    run_binding(m, BINDING, name);
}

/// The static sampler at s0 in binding-test.hlsl, also used for the converter's table.
#[cfg(victory_dxc_metal)]
fn binding_sampler() -> victory_shader::emit::root::RootSampler {
    use victory_shader::emit::root::{RootSampler, Visibility};
    let linear = victory_shader::emit::StaticSampler {
        filter: 0x15,
        address: [1, 1, 1],
        mip_lod_bias: 0.0,
        max_anisotropy: 16,
        comparison: 4,
        border: 2,
        min_lod: 0.0,
        max_lod: f32::MAX,
    };
    RootSampler { sampler: linear, filter: 0x15, register: 0, space: 0, visibility: Visibility::All }
}

/// The same shader built with no root signature, given one by
/// `victory_shader::emit::root` (the Metal backend's way): the converter
/// must read it as DXC's.
#[cfg(victory_dxc_metal)]
#[test]
fn a_root_signature_of_ours_binds_as_dxcs_does() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "a_root_signature_of_ours_binds_as_dxcs_does";
    let Some(m) = bridge(name) else { return };
    let view = |kind, register, space| Param { kind, register, space, visibility: Visibility::All };
    let layout = RootLayout {
        params: vec![
            view(ParamKind::Constants { dwords: 16 }, 0, 0),
            view(ParamKind::Cbv, 3, 1),
            view(ParamKind::Srv, 5, 1),
            view(ParamKind::Uav, 2, 1),
            view(ParamKind::Srv, 0, 2),
            view(ParamKind::Uav, 0, 2),
            view(ParamKind::Srv, 1, 2),
        ],
        samplers: vec![binding_sampler()],
        flags: RootLayout::flags_for(true),
    };
    let container = with_root_signature(BARE, &layout.serialize()).expect("container");
    run_binding(m, &container, name);
}

#[cfg(victory_dxc_metal)]
const BARE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-binding-bare.dxil"));

/// Converts `container` (binding-test.hlsl with a root signature), runs it
/// with every binding filled, and checks every output.
#[cfg(victory_dxc_metal)]
fn run_binding(m: &Metal, container: &[u8], name: &str) {
    let pipeline = match m.compute_pipeline(container) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    assert_eq!(pipeline.threads, [64, 1, 1]);
    // A 4x4 texture of 1.5 everywhere: any filter gives 1.5.
    const RGBA32_FLOAT: u64 = 125;
    let texture = m
        .texture(TextureArgs { kind: 2, format: RGBA32_FLOAT, width: 4, height: 4, usage: 1, storage: 0, ..Default::default() })
        .expect("texture");
    let mut texels = [1.5f32; 64];
    m.texture_region(texture.handle, true, (4, 4), texels.as_mut_ptr().cast(), 64);
    let sampler = m
        .sampler(SamplerArgs { min: 1, mag: 1, lod_max: u64::from(f32::MAX.to_bits()), normalized: 1, ..Default::default() })
        .expect("sampler");
    // Heaps and data, each its own wrap (a heap is bound from its start).
    let (heap, samplers, data) = (Memory::new(1 << 16), Memory::new(1 << 16), Memory::new(1 << 20));
    let (wh, ws, wd) = (
        m.wrap(heap.at, heap.len).unwrap(),
        m.wrap(samplers.at, samplers.len).unwrap(),
        m.wrap(data.at, data.len).unwrap(),
    );
    let at = |offset: u64| wd.gpu + offset;
    // SAFETY: both heaps hold well over 8 entries of 24 bytes.
    unsafe {
        let views = heap.at.cast::<Entry>();
        views.add(5).write(Entry { gpu: 0, view: texture.resource_id, metadata: 0 });
        views.add(7).write(Entry { gpu: at(0x2000), view: 0, metadata: 256 });
        samplers.at.cast::<Entry>().add(3).write(Entry { gpu: sampler.resource_id, view: 0, metadata: 0 });
    }
    let words = data.words();
    words[0x5000 / 4] = 10;
    words[0x6000 / 4] = 100;
    words[0x7000 / 4] = 1000;
    for i in 0..64 {
        words[0x8000 / 4 + i] = 7 * i as u32;
    }
    // The top-level argument buffer, as the converter's reflection lays it
    // out: 16 user-data dwords, each root view's GPU address, then the
    // static sampler table. The heap sampler and s0 use separate bindings.
    let mut arguments = [0u8; 128];
    for (i, v) in [5u32, 3, 7].iter().enumerate() {
        arguments[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, offset) in [0x5000u64, 0x6000, 0x3000, 0x8000, 0x4000, 0x7000].iter().enumerate() {
        arguments[64 + i * 8..72 + i * 8].copy_from_slice(&at(*offset).to_le_bytes());
    }
    let table = crate::descriptor::metal::static_sampler_table(&[binding_sampler()]).expect("static sampler table");
    arguments[112..120].copy_from_slice(&table.to_le_bytes());
    let mut s = Stream::default();
    s.dispatch(pipeline.handle, pipeline.threads, (wh.handle, ws.handle), &arguments, [1, 1, 1]);
    let serial = m.submit(&mut s).expect("submit");
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0);
    let base = 3.0f32.to_bits();
    for i in 0..64u32 {
        assert_eq!(words[0x2000 / 4 + i as usize], base + 7 * i + 10 + 100 + 1000, "output {i}");
    }
    assert_eq!(words[0x4000 / 4], 1, "the written-pages bitmap");
    for h in [wh.handle, ws.handle, wd.handle, texture.handle, sampler.handle, pipeline.handle] {
        m.release(h);
    }
}

#[cfg(victory_dxc_metal)]
const DRAW_VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-vs.dxil"));
#[cfg(victory_dxc_metal)]
const DRAW_PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-ps.dxil"));
#[cfg(victory_dxc_metal)]
const DRAW_MS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-ms.dxil"));

/// mac (`VICTORY_WIRE_OVERLAY`, `wire_overlay`): draw-test.hlsl's triangle, kept as a wire's draw is, is
/// drawn again for a view of 32x32 into the wires' two targets of 64x64, with the library's coverage
/// fragment program in place of a pixel program (the overlay pipeline is made, the pass and the resolve run
/// with no error), and put over a white output, which is darkened where the triangle is not behind the
/// scene depth (cleared to the far plane of a reversed depth). Then with the depth cleared to the near
/// plane: the triangle is behind the scene everywhere and the output stays white, which a depth texture
/// that read as zeros would not give (a wire seen through a wall). Then once more with no pass of wires
/// before: nothing is put over it, as the wires were taken by the output before. All over an output of
/// RGB9E5 packed in R32Uint too, as the title's output is in the game: the resolve's other kernel unpacks,
/// darkens and packs it, to the same value within the format's step, and leaves the word as it was where
/// no wire is.
#[cfg(victory_dxc_metal)]
#[test]
fn a_wire_draw_is_drawn_again_over_the_upscaled_output_and_darkens_it() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "a_wire_draw_is_drawn_again_over_the_upscaled_output_and_darkens_it";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let first = with_root_signature(DRAW_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let overlay = match m.wire_overlay_pipeline(&first, false, 3) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("overlay pipeline: {e}"),
    };
    let output = m
        .texture(TextureArgs { kind: 2, format: format::mtl::RGBA16_FLOAT, width: 64, height: 64, usage: 1 | 2 | 4, storage: 0, ..Default::default() })
        .expect("output");
    let depth = m
        .texture(TextureArgs { kind: 2, format: format::mtl::DEPTH32_FLOAT, width: 32, height: 32, usage: 1 | 4, storage: 2, ..Default::default() })
        .expect("depth");
    // The title's output as the upscaler's packing leaves it: RGB9E5 in R32Uint, read and written by a kernel.
    let packed_output = m
        .texture(TextureArgs { kind: 2, format: format::mtl::R32_UINT, width: 64, height: 64, usage: 1 | 2, storage: 0, ..Default::default() })
        .expect("packed output");
    // White as RGB9E5: three mantissas of 256 under the exponent 16 (256 * 2^(16 - 24) = 1).
    const WHITE_RGB9E5: u32 = 256 | 256 << 9 | 256 << 18 | 16 << 27;
    let unpacked = |v: u32| {
        let scale = 2f32.powi((v >> 27) as i32 - 24);
        [(v & 511) as f32 * scale, (v >> 9 & 511) as f32 * scale, (v >> 18 & 511) as f32 * scale]
    };
    assert_eq!(unpacked(WHITE_RGB9E5), [1.0; 3]);
    let textures = [format::mtl::R16_FLOAT, format::mtl::R32_FLOAT].map(|f| m.texture(wire_overlay::target(f, [64, 64])).expect("the wires' targets").handle);
    let mut float_middle = 0.0;
    // DRAW_VS has clip depth zero. In reversed depth that is at infinity,
    // so it must disappear with the distance fade. Put the same triangle
    // at 20 m with the viewport for the visible and occluded cases.
    let cases = [(true, 0.005, 0.0, true), (true, 0.005, 1.0, false), (false, 0.005, 0.0, false), (true, 0.0, 0.0, false)];
    for (packed, (wires, wire_depth, scene_depth, darkened)) in [false, true].into_iter().flat_map(|p| cases.map(|c| (p, c))) {
        let out = if packed { packed_output.handle } else { output.handle };
        let mut s = Stream::default();
        // The output white; the depth at the far plane (reversed: 0), then at the near one.
        if packed {
            let mut white = vec![WHITE_RGB9E5; 64 * 64];
            m.texture_region(out, true, (64, 64), white.as_mut_ptr().cast(), 256);
        } else {
            s.pass(&[(stream::Attachment { texture: out, load: 1, ..Default::default() }, [1.0; 4])], None, None, (64, 64), 1, 1);
            s.end_pass();
        }
        s.pass(&[], Some((stream::Attachment { texture: depth.handle, load: 1, ..Default::default() }, scene_depth)), None, (32, 32), 1, 1);
        s.end_pass();
        s.barrier();
        let view = wire_overlay::View { input: [32, 32], output: [64, 64], reversed: true, near: 0.1 };
        if wires {
            let mut draw = Stream::default();
            draw.draw(3, 0, 3, 1, 0);
            let viewports = vec![[0.0, 0.0, 32.0, 32.0, wire_depth, 1.0]];
            let kept = [wire_overlay::Capture { view, pipeline: overlay, raster: Default::default(), viewports, stream: draw }];
            wire_overlay::record(&mut s, textures, &view, [0.0; 2], &kept, wire_overlay::config());
        }
        let upscale = wire_overlay::Upscale { view, jitter: [0.0; 2], depth_resource_id: depth.resource_id };
        wire_overlay::resolve(&mut s, textures, out, &upscale, wire_overlay::config());
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let middle = if packed {
            let mut words = vec![0u32; 64 * 64];
            m.texture_region(out, false, (64, 64), words.as_mut_ptr().cast(), 256);
            let word = words[32 * 64 + 32];
            let [red, green, blue] = unpacked(word);
            if darkened {
                // The float output's value within RGB9E5's step there (2^-11), the three channels alike.
                assert!((red - float_middle).abs() < 0.002, "packed: red {red}, the float output's {float_middle}");
                assert!(green == red && blue == red, "packed: {red} {green} {blue} from a white output and a grey wire");
            } else {
                assert_eq!(word, WHITE_RGB9E5, "packed: a word no wire covers was written anew");
            }
            red
        } else {
            let mut pixels = vec![0u8; 64 * 64 * 8];
            m.texture_region(out, false, (64, 64), pixels.as_mut_ptr(), 512);
            // A half float's value (normal numbers and zero are enough here).
            let half = |b: &[u8]| {
                let h = u16::from_le_bytes([b[0], b[1]]);
                let (e, f) = (i32::from(h >> 10 & 31), f32::from(h & 1023));
                if e == 0 { f / 1024.0 * 2f32.powi(-14) } else { (1.0 + f / 1024.0) * 2f32.powi(e - 15) }
            };
            let red = half(&pixels[(32 * 64 + 32) * 8..]);
            if darkened {
                float_middle = red;
            }
            red
        };
        // (With the defaults: coverage 1 times 0.85 toward 0.05 in v / (1 + v) space gives about 0.13.)
        if darkened {
            assert!(middle > 0.0 && middle < 0.6, "the output's middle was not darkened by the wire: red {middle}");
        } else {
            assert!(middle > 0.95, "a wire behind the scene's depth, or none, darkened the output: red {middle}");
        }
        println!(
            "{name}: {} output, scene depth {scene_depth}, wire depth {wire_depth}, a pass of wires {wires}: the output's middle red {middle:.3}",
            if packed { "RGB9E5 in R32Uint" } else { "RGBA16Float" }
        );
    }
    for h in [output.handle, packed_output.handle, depth.handle, overlay, textures[0], textures[1]] {
        m.release(h);
    }
}

#[cfg(victory_dxc_metal)]
const BIAS_PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-bias-ps.dxil"));

/// An instrument, for the eyes (series 5; the question of 18 December
/// about `VICTORY_SAMPLER_SECOND_BIAS`): what the converter's compatibility
/// flags do to a sample through a heap sampler. A sampler's LOD bias is not
/// in its Metal object: it is the metadata of its heap entry
/// (`descriptor::metal::sampler_entry`), which a converted program reads
/// only if it was converted with the LOD bias flag (8). The runs' base
/// (`VICTORY_METAL_MSC_FLAGS=0x487`) is without it.
///
/// bias-test.hlsl samples a texture whose level k holds k in red, at four
/// texels a pixel (level 2 by its derivatives), the four ways a pixel
/// program can, through one sampler entered in the heap with a bias of 0,
/// of -1.585 (three times finer, the console's second bias) and of +1; the
/// red that comes back is the level sampled. And a texture of NaN in red,
/// for the sample-NaN-to-zero flag (32).
///
/// Run by hand under each mask, one process each (the mask is read once):
/// 0x487 (the base), 0x48f (with 8), 0x4a7 (with 32), 0x587 (with 0x100),
/// 0x5af (all three, the default below Apple 10). It prints what it reads
/// and checks only that the plain sample of the plain entry is level 2.
#[cfg(victory_dxc_metal)]
#[test]
#[ignore = "an instrument: run by hand under each VICTORY_METAL_MSC_FLAGS"]
fn a_heap_samplers_lod_bias_by_the_converters_flags() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "a_heap_samplers_lod_bias_by_the_converters_flags";
    let Some(m) = bridge(name) else { return };
    // Eight dwords of user data for the pixel stage; the heaps directly indexed.
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 8 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(BIAS_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA16_FLOAT: u64 = 115;
    const RGBA32_FLOAT: u64 = 125;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA32_FLOAT;
    targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    // 64x64 with seven levels, level k holding k in red (half floats: 0 to 6), 1 in alpha.
    const HALF: [u16; 7] = [0, 0x3c00, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600];
    let chain = m
        .texture(TextureArgs { kind: 2, format: RGBA16_FLOAT, width: 64, height: 64, levels: 7, usage: 1, storage: 0, ..Default::default() })
        .expect("texture");
    for (level, &red) in HALF.iter().enumerate() {
        let side = 64usize >> level;
        let mut texels: Vec<u16> = (0..side * side).flat_map(|_| [red, 0, 0, 0x3c00]).collect();
        m.texture_level(chain.handle, level as u32, (side as u32, side as u32), texels.as_mut_ptr().cast(), side * 8);
    }
    // 4x4 of NaN in red, 1 in green and alpha.
    let nan = m
        .texture(TextureArgs { kind: 2, format: RGBA16_FLOAT, width: 4, height: 4, usage: 1, storage: 0, ..Default::default() })
        .expect("texture");
    let mut texels: Vec<u16> = (0..16).flat_map(|_| [0x7e00u16, 0x3c00, 0, 0x3c00]).collect();
    m.texture_region(nan.handle, true, (4, 4), texels.as_mut_ptr().cast(), 32);
    // Linear in every way, repeating; every level allowed.
    let sampler = m
        .sampler(SamplerArgs { min: 1, mag: 1, mip: 2, u: 2, v: 2, w: 2, lod_max: u64::from(f32::MAX.to_bits()), normalized: 1, ..Default::default() })
        .expect("sampler");
    let target = m
        .texture(TextureArgs { kind: 2, format: RGBA32_FLOAT, width: 16, height: 16, usage: 1 | 4, storage: 0, ..Default::default() })
        .expect("target");
    // The heaps: the two textures at 5 and 6; the sampler at 3, 4 and 5 with each bias as its metadata.
    const BIASES: [f32; 3] = [0.0, -1.585, 1.0];
    let (heap, samplers) = (Memory::new(1 << 16), Memory::new(1 << 16));
    let (wh, ws) = (m.wrap(heap.at, heap.len).unwrap(), m.wrap(samplers.at, samplers.len).unwrap());
    // SAFETY: both heaps hold well over 8 entries of 24 bytes.
    unsafe {
        let views = heap.at.cast::<Entry>();
        views.add(5).write(Entry { gpu: 0, view: chain.resource_id, metadata: 0 });
        views.add(6).write(Entry { gpu: 0, view: nan.resource_id, metadata: 0 });
        for (i, bias) in BIASES.iter().enumerate() {
            samplers.at.cast::<Entry>().add(3 + i).write(Entry { gpu: sampler.resource_id, view: 0, metadata: u64::from(bias.to_bits()) });
        }
    }
    // The target's middle pixel after one draw: texture and sampler by heap index, the way, and the program's floats.
    let shot = |texture: u32, sampler: u32, way: u32, floats: [f32; 3]| -> [f32; 4] {
        let mut arguments = Vec::with_capacity(32);
        for word in [texture, sampler, way, 0] {
            arguments.extend_from_slice(&word.to_le_bytes());
        }
        for float in [floats[0], floats[1], floats[2], 0.0] {
            arguments.extend_from_slice(&float.to_le_bytes());
        }
        let mut s = Stream::default();
        let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
        s.pass(&[(attachment, [0.0; 4])], None, None, (16, 16), 1, 1);
        s.render_pipeline(pipeline.handle, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, 16.0, 16.0, 0.0, 1.0]]);
        s.scissors(&[[0, 0, 16, 16]]);
        s.args(stream::RenderStage::Fragment, (wh.handle, ws.handle), &arguments);
        const TRIANGLE: u64 = 3;
        s.draw(TRIANGLE, 0, 3, 1, 0);
        s.end_pass();
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let mut pixels = vec![0f32; 16 * 16 * 4];
        m.texture_region(target.handle, false, (16, 16), pixels.as_mut_ptr().cast(), 16 * 16);
        let at = (8 * 16 + 8) * 4;
        [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
    };
    // Four texels a pixel: level 2 by the derivatives. SampleLevel asks for level 2, SampleBias for a bias of 0.
    const SCALE: f32 = 4.0 / 64.0;
    println!("{name}: VICTORY_METAL_MSC_FLAGS={:?}, VICTORY_METAL_MSC_APPLE10_FLAGS={:?}", std::env::var("VICTORY_METAL_MSC_FLAGS").ok(), std::env::var("VICTORY_METAL_MSC_APPLE10_FLAGS").ok());
    let mut plain = [0f32; 3];
    for (way, what) in ["Sample", "SampleLevel(2)", "SampleBias(0)", "SampleGrad"].iter().enumerate() {
        let levels: Vec<f32> = (0..BIASES.len()).map(|i| shot(5, 3 + i as u32, way as u32, [SCALE, 2.0, 0.0])[0]).collect();
        println!("  {what:<15} the level sampled with the entry's bias 0: {:.3}; -1.585: {:.3}; +1: {:.3}", levels[0], levels[1], levels[2]);
        if way == 0 {
            plain.copy_from_slice(&levels);
        }
    }
    // A bias of the program's own (`crate::road_normals`) reaches the sample whatever the flags are.
    for bias in [1.0f32, 1.585, 2.0] {
        let level = shot(5, 3, 2, [SCALE, 2.0, bias])[0];
        println!("  SampleBias({bias}) the level sampled with the entry's bias 0: {level:.3}");
        // (With 0x100 every sample is of level 0.)
        if plain[0] > 1.0 {
            assert!((level - 2.0 - bias).abs() < 0.05, "SampleBias({bias}) is level {level}");
        }
    }
    let reaches = (plain[1] - plain[0]).abs() > 0.5 && (plain[2] - plain[0]).abs() > 0.5;
    println!("  the heap entry's LOD bias {} a plain Sample", if reaches { "REACHES" } else { "does NOT reach" });
    // The whole texel of a plain sample: red the level, alpha 1 where a texel was read.
    println!("  a plain Sample with the entry's bias 0, the whole texel: {:?}", shot(5, 3, 0, [SCALE, 2.0, 0.0]));
    let of_nan = shot(6, 3, 1, [SCALE, 0.0, 0.0]);
    println!("  a texel of NaN in red, 1 in green, sampled: {of_nan:?}");
    assert!((plain[0] - 2.0).abs() < 0.05, "the plain sample of the plain entry is level {}, not 2", plain[0]);
    for h in [wh.handle, ws.handle, chain.handle, nan.handle, target.handle, sampler.handle, pipeline.handle] {
        m.release(h);
    }
}

#[cfg(victory_dxc_metal)]
const SMALL_VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-small-vs.dxil"));
#[cfg(victory_dxc_metal)]
const SMALL_PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-small-ps.dxil"));

/// `VICTORY_METAL_SMALL_PASSES`: the kernel gives the picture of the pass it
/// stands for (small-pass-test.hlsl, written as the title's two programs work),
/// into the formats such targets have, along x and along y.
///
/// Through a nearest sampler, bit for bit: what is stored is rounded as a
/// pass's colour is. Through a linear one a texel may be one step of the format
/// off: the pass's coordinate is interpolated, the kernel's worked out; at the
/// edges of lights far over 1, fewer than one texel of 1000 more. And the
/// static sampler's bias is added to the level, no pair gives black with alpha
/// 1, and a kernel or a pass behind the kernel in the same stream sees its texels.
#[cfg(victory_dxc_metal)]
#[test]
fn a_small_pass_as_a_kernel_gives_the_passs_picture() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "a_small_pass_as_a_kernel_gives_the_passs_picture";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(SMALL_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(SMALL_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const R16_FLOAT: u64 = 25;
    const RGBA8_UNORM: u64 = 70;
    const RG11B10_FLOAT: u64 = 92;
    const RGBA16_FLOAT: u64 = 115;
    const RGBA32_FLOAT: u64 = 125;
    // (An odd side: no texel's middle falls on the border of two texels of either level, where the nearest sampler
    // takes the one or the other by the last bit of the coordinate.)
    const FROM: usize = 127;
    const SIZE: (u32, u32) = (240, 135);
    const TEXELS: usize = (SIZE.0 * SIZE.1) as usize;
    let arrays = std::env::var("VICTORY_METAL_MSC_FLAGS").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).is_none_or(|f| f & 0x200 != 0);
    if arrays {
        println!("SKIPPED {name}: the converter reads 2D textures as arrays (VICTORY_METAL_MSC_FLAGS=0x487 does not)");
        return;
    }
    // Two levels of noise from a half to one, the second level another noise.
    let mut seed = 0x2545_f491u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        0.5 + (seed >> 9) as f32 / (1u32 << 24) as f32
    };
    // And as light that glows is: nearly black, one texel of 32 at 16 to 512, with nothing between the two.
    let [source, bright] = [false, true].map(|bright| {
        let source = m
            .texture(TextureArgs { kind: 2, format: RGBA32_FLOAT, width: FROM as u64, height: FROM as u64, levels: 2, usage: 1, storage: 0, ..Default::default() })
            .expect("source");
        for level in 0..2usize {
            let side = FROM >> level;
            let mut texels: Vec<f32> = (0..side * side * 4).map(|_| noise()).collect();
            if bright {
                for texel in texels.chunks_mut(4) {
                    let light = if texel[3] > 1.0 - 0.5 / 32.0 { 16f32 * 32f32.powf(2.0 * texel[0] - 1.0) } else { 0.02 };
                    texel.iter_mut().for_each(|v| *v *= light);
                }
            }
            m.texture_level(source.handle, level as u32, (side as u32, side as u32), texels.as_mut_ptr().cast(), side * 16);
        }
        source
    });
    // The heap: the weights at slot 1, the texture at 2, the constants at 3; the static samplers' table behind it.
    const WEIGHTS: usize = 0x1000;
    const CONSTANTS: usize = 0x2000;
    const TABLE: usize = 0x3000;
    let (memory, samplers) = (Memory::new(1 << 16), Memory::new(1 << 16));
    let (w, ws) = (m.wrap(memory.at, memory.len).unwrap(), m.wrap(samplers.at, samplers.len).unwrap());
    const PAIRS: usize = 5;
    let float = |at: usize, v: f32| memory.bytes()[at..at + 4].copy_from_slice(&v.to_le_bytes());
    for i in 0..PAIRS {
        float(WEIGHTS + 8 * i, 1.37 * i as f32);
        float(WEIGHTS + 8 * i + 4, 0.17 - 0.03 * i as f32);
    }
    float(CONSTANTS, 1.0 / FROM as f32);
    float(CONSTANTS + 4, 1.0 / FROM as f32);
    let put = |at: *mut u8, slot: usize, entry: Entry| {
        // SAFETY: inside the test's own memory, 24 bytes a slot; the GPU is idle.
        unsafe { at.cast::<Entry>().add(slot).write_unaligned(entry) }
    };
    put(memory.at, 1, Entry { gpu: w.gpu + WEIGHTS as u64, view: 0, metadata: 8 * PAIRS as u64 });
    put(memory.at, 2, Entry { gpu: 0, view: source.resource_id, metadata: 0 });
    put(memory.at, 3, Entry { gpu: w.gpu + CONSTANTS as u64, view: 0, metadata: 128 });
    const USER: u32 = 32;
    let filters = [0u64, 1].map(|linear| {
        m.sampler(SamplerArgs { min: linear, mag: linear, mip: 1, u: 0, v: 0, w: 0, lod_max: u64::from(f32::MAX.to_bits()), normalized: 1, ..Default::default() })
            .expect("sampler")
    });
    // The steps between two texels of a format, by its fields (alpha last).
    let fields = |format: u64, bytes: &[u8]| -> Vec<[u32; 4]> {
        match format {
            RG11B10_FLOAT => bytes.chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).map(|v| [v & 0x7ff, v >> 11 & 0x7ff, v >> 22, 0]).collect(),
            RGBA8_UNORM => bytes.chunks(4).map(|b| std::array::from_fn(|i| u32::from(b[i]))).collect(),
            R16_FLOAT => bytes.chunks(2).map(|b| [u32::from(u16::from_le_bytes([b[0], b[1]])), 0, 0, 0]).collect(),
            _ => bytes.chunks(8).map(|b| std::array::from_fn(|i| u32::from(u16::from_le_bytes([b[2 * i], b[2 * i + 1]])))).collect(),
        }
    };
    let mut made = Vec::new();
    // (R16F with the title's own mask, red, green and blue: its two programs' targets are of it.)
    for (format, bytes, mask) in [(RG11B10_FLOAT, 4usize, 15), (RGBA16_FLOAT, 8, 15), (RGBA8_UNORM, 4, 15), (R16_FLOAT, 2, 14)] {
        let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
        targets.colors[0] = format;
        targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], mask);
        let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[]) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        let target = || {
            let args = TextureArgs { kind: 2, format, width: SIZE.0.into(), height: SIZE.1.into(), usage: 1 | 2 | 4, storage: 0, ..Default::default() };
            m.texture(args).expect("target")
        };
        let (drawn, written, behind) = (target(), target(), target());
        let row = SIZE.0 as usize * bytes;
        let texels = |handle| {
            let mut out = vec![0u8; row * SIZE.1 as usize];
            m.texture_region(handle, false, SIZE, out.as_mut_ptr(), row);
            fields(format, &out)
        };
        let run = |s: &mut Stream| {
            let serial = m.submit(s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
            assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
            assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        };
        // (Its three views from slot `first` on; `left`: said to be a small pass left a pass.)
        let pass_of = |s: &mut Stream, target: u64, way: u32, first: u32, left: bool| {
            let arguments: Vec<u8> = [first, first + 1, first + 2, way].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
            let attachment = stream::Attachment { texture: target, load: 1, ..Default::default() };
            s.pass(&[(attachment, [0.0; 4])], None, None, SIZE, 1, 1);
            s.render_pipeline(pipeline.handle, 0);
            s.raster(0, 0, 0, [0.0; 3], 0);
            s.viewports(&[[0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32, 0.0, 1.0]]);
            s.scissors(&[[0, 0, SIZE.0, SIZE.1]]);
            s.args(stream::RenderStage::Fragment, (w.handle, ws.handle), &arguments);
            s.draw(3, 0, 3, 1, 0);
            if left {
                s.small_pass_left();
            }
            s.end_pass();
        };
        let pass = |s: &mut Stream, target: u64, way: u32| pass_of(s, target, way, 1, false);
        let sampler = |linear: usize, bias: f32| {
            put(samplers.at, 0, Entry { gpu: filters[linear].resource_id, view: 0, metadata: 0 });
            put(memory.at.wrapping_add(TABLE), 0, Entry { gpu: filters[linear].resource_id, view: 0, metadata: u64::from(bias.to_bits()) });
        };
        let kernel = |s: &mut Stream, target: u64, way: u32| s.small_pass(way.into(), w.handle, w.gpu + TABLE as u64, USER, target, SIZE);
        // The largest step between two pictures, and the texels that differ.
        let apart = |a: &[[u32; 4]], b: &[[u32; 4]]| {
            let steps = a.iter().zip(b).map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0));
            steps.fold((0, 0), |(most, n), d| (most.max(d), n + usize::from(d != 0)))
        };
        for linear in [0, 1] {
            for way in [0, 1] {
                for (level, bias) in [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0)] {
                    memory.bytes()[CONSTANTS + 8..CONSTANTS + 12].copy_from_slice(&(PAIRS as i32).to_le_bytes());
                    // (The pass's sampler is of the heap, whose bias the converter leaves out: it asks for the level itself.)
                    float(CONSTANTS + 120, level + bias);
                    sampler(linear, 0.0);
                    let mut s = Stream::default();
                    pass(&mut s, drawn.handle, way);
                    run(&mut s);
                    float(CONSTANTS + 120, level);
                    sampler(linear, bias);
                    let mut s = Stream::default();
                    kernel(&mut s, written.handle, way);
                    run(&mut s);
                    let (want, got) = (texels(drawn.handle), texels(written.handle));
                    assert!(want.iter().any(|t| *t != want[0]), "{name}: the pass drew one colour");
                    let (most, n) = apart(&want, &got);
                    println!("{name}: format {format}, linear {linear}, way {way}, level {level}, bias {bias}: {n} of {TEXELS} texels differ, by {most} at most");
                    assert!(most <= linear as u32, "{name}: format {format}, linear {linear}, way {way}: {n} texels, by {most}");
                }
            }
        }
        // The bright source: a step of the coordinate the sampler sees is a larger part of a light's edge.
        put(memory.at, 2, Entry { gpu: 0, view: bright.resource_id, metadata: 0 });
        float(CONSTANTS + 120, 0.0);
        for linear in [0, 1] {
            for way in [0, 1] {
                sampler(linear, 0.0);
                let mut s = Stream::default();
                pass(&mut s, drawn.handle, way);
                kernel(&mut s, written.handle, way);
                run(&mut s);
                let (want, got) = (texels(drawn.handle), texels(written.handle));
                let (most, n) = apart(&want, &got);
                let steps: Vec<u32> = want.iter().zip(&got).map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)).collect();
                let over = steps.iter().filter(|s| **s > 1).count();
                let at = steps.iter().position(|s| *s == most).unwrap_or(0);
                println!(
                    "{name}: bright, format {format}, linear {linear}, way {way}: {n} of {TEXELS} texels differ, {over} by over 1, by {most} at most, at {},{}: {:?} {:?}",
                    at % SIZE.0 as usize,
                    at / SIZE.0 as usize,
                    want[at],
                    got[at]
                );
                // (The two coordinates differ by an ulp or two, and the sampler sees them in 256ths of a texel: now and
                // then the next one, 1/256 of the light's edge. 32 steps of a half float are 1.6 to 3.1 %.)
                let far = if matches!(format, RGBA16_FLOAT | R16_FLOAT) { 32 } else { 2 };
                assert!(most <= linear as u32 * far && over * 1000 <= TEXELS, "{name}: bright, format {format}, linear {linear}, way {way}: {over} over 1, by {most}");
            }
        }
        // As the title has it: the source too is an R16F texture of the target's size, here the bright one copied.
        if format == R16_FLOAT {
            let set = |pairs: i32, weight: f32, step: (f32, f32)| {
                memory.bytes()[CONSTANTS + 8..CONSTANTS + 12].copy_from_slice(&pairs.to_le_bytes());
                float(WEIGHTS + 4, weight);
                float(CONSTANTS, step.0);
                float(CONSTANTS + 4, step.1);
            };
            set(1, 0.5, (0.0, 0.0));
            sampler(0, 0.0);
            let mut s = Stream::default();
            kernel(&mut s, behind.handle, 0);
            run(&mut s);
            put(memory.at, 2, Entry { gpu: 0, view: behind.resource_id, metadata: 0 });
            set(PAIRS as i32, 0.17, (1.0 / SIZE.0 as f32, 1.0 / SIZE.1 as f32));
            sampler(1, 0.0);
            for way in [0, 1] {
                let mut s = Stream::default();
                pass(&mut s, drawn.handle, way);
                kernel(&mut s, written.handle, way);
                run(&mut s);
                let (want, got) = (texels(drawn.handle), texels(written.handle));
                assert!(want.iter().any(|t| *t != want[0]), "{name}: the pass drew one colour");
                let (most, n) = apart(&want, &got);
                let over = want.iter().zip(&got).filter(|(a, b)| a[0].abs_diff(b[0]) > 1).count();
                println!("{name}: R16F from R16F of its size, bright, linear, way {way}: {n} of {TEXELS} texels differ, {over} by over 1, by {most} at most");
                // The only size and view pair eligible for actual draw replacement.
                assert_eq!((most, n), (0, 0), "{name}: same-size R16F, way {way}: {over} over 1");
            }
            set(PAIRS as i32, 0.17, (1.0 / FROM as f32, 1.0 / FROM as f32));
        }
        put(memory.at, 2, Entry { gpu: 0, view: source.resource_id, metadata: 0 });
        // No pair: black, alpha 1, as the program leaves it.
        memory.bytes()[CONSTANTS + 8..CONSTANTS + 12].fill(0);
        let mut s = Stream::default();
        pass(&mut s, drawn.handle, 0);
        kernel(&mut s, written.handle, 0);
        run(&mut s);
        assert_eq!(apart(&texels(drawn.handle), &texels(written.handle)), (0, 0), "{name}: format {format}, no pair");
        // Behind a kernel one that reads its texels, and then a pass that does, with no barrier recorded between.
        memory.bytes()[CONSTANTS + 8..CONSTANTS + 12].copy_from_slice(&1i32.to_le_bytes());
        float(WEIGHTS + 4, 0.5);
        float(CONSTANTS + 120, 0.0);
        sampler(0, 0.0);
        let mut s = Stream::default();
        kernel(&mut s, written.handle, 0);
        run(&mut s);
        let copied = texels(written.handle);
        put(memory.at, 6, Entry { gpu: w.gpu + WEIGHTS as u64, view: 0, metadata: 8 * PAIRS as u64 });
        put(memory.at, 7, Entry { gpu: 0, view: written.resource_id, metadata: 0 });
        put(memory.at, 8, Entry { gpu: w.gpu + CONSTANTS as u64, view: 0, metadata: 128 });
        let clear = stream::Attachment { texture: written.handle, load: 1, ..Default::default() };
        let mut s = Stream::default();
        s.pass(&[(clear, [0.0; 4])], None, None, SIZE, 1, 1);
        s.end_pass();
        kernel(&mut s, written.handle, 0);
        s.small_pass(1, w.handle, w.gpu + TABLE as u64, 6 * 32, behind.handle, SIZE);
        run(&mut s);
        assert_eq!(apart(&copied, &texels(behind.handle)), (0, 0), "{name}: format {format}: a kernel behind a kernel");
        let mut s = Stream::default();
        s.pass(&[(clear, [0.0; 4])], None, None, SIZE, 1, 1);
        s.end_pass();
        kernel(&mut s, written.handle, 0);
        pass_of(&mut s, behind.handle, 1, 6, false);
        run(&mut s);
        assert_eq!(apart(&copied, &texels(behind.handle)), (0, 0), "{name}: format {format}: a pass behind a kernel");
        // With VICTORY_METAL_GPU_TIMES=1, 6 s of both between two other passes, for the "small pass stretches" line (read by eye).
        let begun = std::time::Instant::now();
        while format == RG11B10_FLOAT && std::env::var("VICTORY_METAL_GPU_TIMES").is_ok_and(|v| v == "1") && begun.elapsed() < Duration::from_secs(6) {
            for kernels in [false, true] {
                let mut s = Stream::default();
                pass(&mut s, drawn.handle, 0);
                for way in [0, 1] {
                    if kernels { kernel(&mut s, written.handle, way) } else { pass_of(&mut s, written.handle, way, 1, true) }
                }
                pass(&mut s, drawn.handle, 1);
                run(&mut s);
            }
        }
        made.extend([pipeline.handle, drawn.handle, written.handle, behind.handle]);
        float(WEIGHTS + 4, 0.17);
    }
    made.extend([source.handle, bright.handle, w.handle, ws.handle, filters[0].handle, filters[1].handle]);
    for h in made {
        m.release(h);
    }
}

/// Draws draw-test.hlsl's triangle over a 64x64 RGBA8 target, from its
/// vertex program or (with `mesh`) its mesh program, with each stage given
/// its root signature as the backend gives it, and checks every pixel took
/// the pixel program's colour from its user data.
#[cfg(victory_dxc_metal)]
fn draw_triangle(name: &str, mesh: bool) {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let Some(m) = bridge(name) else { return };
    // The pipeline's root signature: 4 dwords of user data for the pixel
    // stage; nothing for the first stage.
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let first_stage = if mesh { Visibility::Mesh } else { Visibility::Vertex };
    let first = with_root_signature(if mesh { DRAW_MS } else { DRAW_VS }, &layout.for_stage(first_stage).serialize()).unwrap();
    let pixel = with_root_signature(DRAW_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA8_UNORM: u64 = 70;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA8_UNORM;
    targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    let program = if mesh { crate::metal::Program::Mesh(&first) } else { crate::metal::Program::Vertex(&first) };
    let pipeline = match m.render_pipeline(program, Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    if mesh {
        assert_eq!(pipeline.threads, [1, 1, 1]);
    }
    // Shader read, render target; shared, so the CPU reads it back.
    let target = m
        .texture(TextureArgs { kind: 2, format: RGBA8_UNORM, width: 64, height: 64, usage: 1 | 4, storage: 0, ..Default::default() })
        .expect("target");
    let colour = [0.25f32, 0.5, 0.75, 1.0];
    let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut s = Stream::default();
    let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
    s.pass(&[(attachment, [0.0; 4])], None, None, (64, 64), 1, 1);
    s.render_pipeline(pipeline.handle, 0);
    s.raster(0, 0, 0, [0.0; 3], 0);
    s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
    s.scissors(&[[0, 0, 64, 64]]);
    s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
    const TRIANGLE: u64 = 3;
    if mesh {
        s.draw_mesh([1, 1, 1], pipeline.threads);
    } else {
        s.draw(TRIANGLE, 0, 3, 1, 0);
    }
    s.end_pass();
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    let mut pixels = vec![0u8; 64 * 64 * 4];
    m.texture_region(target.handle, false, (64, 64), pixels.as_mut_ptr(), 256);
    let want = [64u8, 128, 191, 255];
    let wrong = pixels.chunks(4).filter(|p| p.iter().zip(want).any(|(&a, b)| a.abs_diff(b) > 1)).count();
    assert_eq!(wrong, 0, "{wrong} of 4096 pixels are not {want:?}; the first is {:?}", &pixels[..4]);
    for h in [target.handle, pipeline.handle] {
        m.release(h);
    }
}

#[cfg(victory_dxc_metal)]
#[test]
fn a_vertex_and_pixel_pipeline_draws_with_its_own_root_signatures() {
    draw_triangle("a_vertex_and_pixel_pipeline_draws_with_its_own_root_signatures", false);
}

#[cfg(victory_dxc_metal)]
#[test]
fn a_mesh_and_pixel_pipeline_draws_with_its_own_root_signatures() {
    draw_triangle("a_mesh_and_pixel_pipeline_draws_with_its_own_root_signatures", true);
}

#[cfg(victory_dxc_metal)]
const DRAW_DUAL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-dual.dxil"));

/// Dual-source blending (D3D12's SRC1 factors): the target takes the first
/// source times the second, (0.25, 0.5, 0.75, 1) x 0.5. Metal refuses such
/// a pipeline unless the pixel program writes the second source as target
/// 0's index 1, which the converter does when told to.
#[cfg(victory_dxc_metal)]
#[test]
fn a_dual_source_blend_reads_the_pixel_programs_second_target() {
    dual_source_pixels(
        "a_dual_source_blend_reads_the_pixel_programs_second_target",
        blend_word(true, [15, 0, 0], [17, 0, 0], 15),
        [0.25, 0.5, 0.75, 1.0], [0.0; 4], [32, 64, 96, 128],
    );
}

/// The listed variant adds the first source to the destination times the
/// second source. Use a nonzero destination and keep alpha below saturation.
#[cfg(victory_dxc_metal)]
#[test]
fn listed_dual_source_weights_the_destination() {
    dual_source_pixels(
        "listed_dual_source_weights_the_destination",
        blend_word(true, [1, 15, 0], [1, 17, 0], 15),
        [0.125, 0.25, 0.375, 0.5], [0.5; 4], [96, 128, 160, 192],
    );
}

#[cfg(victory_dxc_metal)]
fn dual_source_pixels(name: &str, blend: u64, colour: [f32; 4], clear: [f32; 4], want: [u8; 4]) {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(DRAW_DUAL, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA8_UNORM: u64 = 70;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA8_UNORM;
    targets.blend[0] = blend;
    let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let target = m
        .texture(TextureArgs { kind: 2, format: RGBA8_UNORM, width: 64, height: 64, usage: 1 | 4, storage: 0, ..Default::default() })
        .expect("target");
    let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut s = Stream::default();
    let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
    s.pass(&[(attachment, clear)], None, None, (64, 64), 1, 1);
    s.render_pipeline(pipeline.handle, 0);
    s.raster(0, 0, 0, [0.0; 3], 0);
    s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
    s.scissors(&[[0, 0, 64, 64]]);
    s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
    s.draw(3, 0, 3, 1, 0);
    s.end_pass();
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    let mut pixels = vec![0u8; 64 * 64 * 4];
    m.texture_region(target.handle, false, (64, 64), pixels.as_mut_ptr(), 256);
    let wrong = pixels.chunks(4).filter(|p| p.iter().zip(want).any(|(&a, b)| a.abs_diff(b) > 1)).count();
    assert_eq!(wrong, 0, "{wrong} of 4096 pixels are not {want:?}; the first is {:?}", &pixels[..4]);
    for h in [target.handle, pipeline.handle] {
        m.release(h);
    }
}

#[cfg(victory_dxc_metal)]
const DRAW_INPUT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-input.dxil"));

/// An input layout through Metal's vertex fetch: vs_input reads POSITION
/// (two floats) from the title's slot 0, a vertex buffer in title memory
/// with a stride of 12 (the stride comes with the draw's buffers); two
/// triangles cover the target's left half, every pixel checked.
#[cfg(victory_dxc_metal)]
#[test]
fn an_input_layout_reads_vertex_buffers_through_metals_vertex_fetch() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "an_input_layout_reads_vertex_buffers_through_metals_vertex_fetch";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_INPUT, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(DRAW_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA8_UNORM: u64 = 70;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA8_UNORM;
    targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    let mut position = VertexInput { format: 29, ..Default::default() };
    position.name[..9].copy_from_slice(b"position0");
    let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[position]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let memory = Memory::new(1 << 16);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    // The left half, x in [-1, 0]: two triangles, 12 bytes a vertex.
    let corners = [[-1.0f32, 1.0], [0.0, 1.0], [-1.0, -1.0], [0.0, 1.0], [0.0, -1.0], [-1.0, -1.0]];
    for (i, c) in corners.iter().enumerate() {
        memory.bytes()[i * 12..i * 12 + 4].copy_from_slice(&c[0].to_le_bytes());
        memory.bytes()[i * 12 + 4..i * 12 + 8].copy_from_slice(&c[1].to_le_bytes());
    }
    let target = m
        .texture(TextureArgs { kind: 2, format: RGBA8_UNORM, width: 64, height: 64, usage: 1 | 4, storage: 0, ..Default::default() })
        .expect("target");
    let colour = [0.25f32, 0.5, 0.75, 1.0];
    let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut s = Stream::default();
    let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
    s.pass(&[(attachment, [0.0; 4])], None, None, (64, 64), 1, 1);
    s.render_pipeline(pipeline.handle, 0);
    s.raster(0, 0, 0, [0.0; 3], 0);
    s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
    s.scissors(&[[0, 0, 64, 64]]);
    s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
    s.vertex_buffers(&[(0, w.handle, 0, 12)]);
    s.draw(3, 0, 6, 1, 0);
    s.end_pass();
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    let mut pixels = vec![0u8; 64 * 64 * 4];
    m.texture_region(target.handle, false, (64, 64), pixels.as_mut_ptr(), 256);
    let want = [64u8, 128, 191, 255];
    let wrong = pixels
        .chunks(4)
        .enumerate()
        .filter(|(i, p)| {
            let expected = if i % 64 < 32 { want } else { [0; 4] };
            p.iter().zip(expected).any(|(&a, b)| a.abs_diff(b) > 1)
        })
        .count();
    assert_eq!(wrong, 0, "{wrong} of 4096 pixels wrong");
    m.release(target.handle);
    m.release(w.handle);
    m.release(pipeline.handle);
}

#[cfg(victory_dxc_metal)]
const DRAW_RECT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-rect.dxil"));

/// Rectangle lists as the backend draws them: draw-test.hlsl's vs_rect with
/// the geometry shader the D3D12 path makes for it (`rectangle_gs`), through
/// the converter's geometry emulation. 16 rectangles with their right angle
/// at each corner in turn, drawn as 2 instances of 8; then 8 of them picked
/// by 16-bit indices from the second half of a 16-rectangle draw. Every
/// pixel is checked: the rectangles' in the pixel program's colour, the
/// rest clear.
#[cfg(victory_dxc_metal)]
#[test]
fn rectangle_lists_draw_through_the_geometry_emulation() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "rectangle_lists_draw_through_the_geometry_emulation";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_RECT, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let geometry = victory_shader::emit::rectangle_gs(&vertex).expect("the rectangle geometry shader");
    let pixel = with_root_signature(DRAW_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA8_UNORM: u64 = 70;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA8_UNORM;
    targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    let program = crate::metal::Program::Geometry { vertex: &vertex, geometry: &geometry };
    let pipeline = match m.render_pipeline(program, Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let [vertices, prims, instances] = pipeline.threads;
    assert!(vertices >= 3 && vertices % 3 == 0 && prims > 0 && instances == 1, "sizes {:?}", pipeline.threads);
    // The indices: rectangles 8 to 15, as a 16-bit index buffer in title
    // memory (wrapped, as the recorder finds it).
    let memory = Memory::new(64 << 10);
    for (i, v) in memory.bytes().chunks_mut(2).take(24).enumerate() {
        v.copy_from_slice(&(24 + i as u16).to_le_bytes());
    }
    let wrapped = m.wrap(memory.at, memory.len).expect("wrap the indices");
    let colour = [0.25f32, 0.5, 0.75, 1.0];
    let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
    for indexed in [false, true] {
        let target = m
            .texture(TextureArgs { kind: 2, format: RGBA8_UNORM, width: 64, height: 64, usage: 1 | 4, storage: 0, ..Default::default() })
            .expect("target");
        let mut s = Stream::default();
        let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
        s.pass(&[(attachment, [0.0; 4])], None, None, (64, 64), 1, 1);
        s.render_pipeline(pipeline.handle, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
        s.scissors(&[[0, 0, 64, 64]]);
        s.args(stream::RenderStage::Object, (0, 0), &[]);
        s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
        if indexed {
            let at = stream::GeometryIndices { wide: false, address: wrapped.gpu };
            s.draw_geometry(pipeline.threads, Some(at), 24, 1, 0, 0, 0);
        } else {
            s.draw_geometry(pipeline.threads, None, 24, 2, 0, 0, 0);
        }
        s.end_pass();
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let mut pixels = vec![0u8; 64 * 64 * 4];
        m.texture_region(target.handle, false, (64, 64), pixels.as_mut_ptr(), 256);
        let want = [64u8, 128, 191, 255];
        let first = if indexed { 8 } else { 0 };
        let mut wrong = Vec::new();
        for (i, p) in pixels.chunks(4).enumerate() {
            // Row 0 is clip space's top (y = 1).
            let (x, y) = (i % 64, 63 - i / 64);
            let r = y / 16 * 4 + x / 16;
            let inside = (first..16).contains(&r) && (4..12).contains(&(x % 16)) && (4..12).contains(&(y % 16));
            let expected = if inside { want } else { [0; 4] };
            if p.iter().zip(expected).any(|(&a, b)| a.abs_diff(b) > 1) {
                wrong.push((x, y));
            }
        }
        assert!(wrong.is_empty(), "indexed {indexed}: {} pixels wrong, the first at {:?}", wrong.len(), wrong.first());
        m.release(target.handle);
    }
    for h in [wrapped.handle, pipeline.handle] {
        m.release(h);
    }
}

/// The pictures of rectangle lists drawn through the geometry emulation and
/// by a vertex program that completes them (`VICTORY_METAL_RECT_VERTEX`), as
/// bytes: two colour targets of four floats a pixel (later over earlier), one
/// after the other. `arguments` are the vertex stage's; the draw is `count`
/// vertices from `first`, `instances` from `base`; `indirect` from a buffer.
#[derive(Clone, Copy)]
struct RectangleDraw<'a> {
    pipelines: [(Handle, [u64; 3]); 2],
    heap: Handle,
    arguments: &'a [u8],
    size: u32,
    count: u32,
    first: u32,
    instances: u32,
    base: u32,
    indirect: bool,
}

impl RectangleDraw<'_> {
    fn pictures(&self, m: &Metal) -> [Vec<u32>; 2] {
        const RGBA32_FLOAT: u64 = 125;
        let size = u64::from(self.size);
        let bytes = 16 * size * size;
        let out = m.new_buffer((2 * bytes as usize).next_multiple_of(65536)).expect("readback");
        let records = m.new_buffer(65536).expect("records");
        // SAFETY: the GPU has not seen the buffer yet.
        unsafe { (records.cpu as *mut [u32; 4]).write([self.count, self.instances, self.first, self.base]) };
        let targets = [(); 2].map(|_| {
            m.texture(TextureArgs { kind: 2, format: RGBA32_FLOAT, width: size, height: size, usage: 1 | 4, storage: 2, ..Default::default() }).expect("target")
        });
        let pictures = [false, true].map(|by_vertices| {
            let (pipeline, sizes) = self.pipelines[usize::from(by_vertices)];
            let mut s = Stream::default();
            let cleared = |texture: Handle| (stream::Attachment { texture, load: 1, ..Default::default() }, [-7.0; 4]);
            s.pass(&[cleared(targets[0].handle), cleared(targets[1].handle)], None, None, (self.size, self.size), 1, 1);
            s.render_pipeline(pipeline, 0);
            s.raster(0, 0, 0, [0.0; 3], 0);
            s.viewports(&[[0.0, 0.0, self.size as f32, self.size as f32, 0.0, 1.0]]);
            s.scissors(&[[0, 0, self.size, self.size]]);
            let stage = if by_vertices { stream::RenderStage::Vertex } else { stream::RenderStage::Object };
            s.args(stage, (self.heap, 0), self.arguments);
            s.args(stream::RenderStage::Fragment, (self.heap, 0), &[]);
            match (by_vertices, self.indirect) {
                (false, false) => s.draw_geometry(sizes, None, self.count, self.instances, self.first, 0, self.base),
                (true, false) => s.draw(3, 0, self.count / 3 * 6, self.instances, self.base),
                (false, true) => s.indirect(stream::Indirect::Geometry { sizes: sizes, indices: None }, (records.handle, 0), 16, 1, None, 65535),
                (true, true) => s.indirect(stream::Indirect::Rectangles, (records.handle, 0), 16, 1, None, 65535),
            }
            s.end_pass();
            s.barrier();
            for (k, t) in targets.iter().enumerate() {
                s.download(t.handle, 0, 0, [0; 3], [self.size, self.size, 1], out.handle, k as u64 * bytes, 16 * size, bytes);
            }
            let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
            assert!(m.wait(serial, Duration::from_secs(10)) >= serial, "the GPU did not finish");
            assert_eq!(m.errors(), 0, "a command buffer ended in an error");
            // SAFETY: the GPU is done; two pictures.
            unsafe { std::slice::from_raw_parts(out.cpu as *const u32, (2 * bytes / 4) as usize) }.to_vec()
        });
        for h in [targets[0].handle, targets[1].handle, out.handle, records.handle] {
            m.release(h);
        }
        pictures
    }
}

/// Targets of two pictures of four floats a pixel.
fn two_pictures() -> RenderTargets {
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    for k in 0..2 {
        targets.colors[k] = 125;
        targets.blend[k] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    }
    targets
}

/// `VICTORY_METAL_RECT_VERTEX`: rectangles a vertex program completes are
/// those of the geometry program, to the bit, in the same order: every pixel
/// has the same attribute (of all three corners of its triangle), the same
/// number (of the triangle's first) and is of the same rectangle where they
/// lie over each other.
#[test]
fn rectangles_by_the_vertex_program_are_those_of_the_geometry_program() {
    use victory_shader::emit::root::{RootLayout, Visibility, with_root_signature};
    use victory_shader::emit::test_programs;
    let name = "rectangles_by_the_vertex_program_are_those_of_the_geometry_program";
    let Some(m) = bridge(name).filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else { return };
    let layout = RootLayout { params: Vec::new(), samplers: Vec::new(), flags: RootLayout::flags_for(false) };
    let signed = |p: &[u8], v| with_root_signature(p, &layout.for_stage(v).serialize()).expect("root signature");
    let [first, second] = [false, true].map(|by_itself| signed(&test_programs::rectangles(by_itself), Visibility::Vertex));
    assert!(first != second, "the program is as it was");
    let geometry = victory_shader::emit::rectangle_gs(&first).expect("the rectangle geometry shader");
    let pixel = signed(&test_programs::rectangles_pixel(true), Visibility::Pixel);
    let made = [crate::metal::Program::Geometry { vertex: &first, geometry: &geometry }, crate::metal::Program::Vertex(&second)]
        .map(|p| m.render_pipeline(p, Some(&pixel), &two_pictures(), &[]).expect("pipeline"));
    let draw = RectangleDraw { pipelines: [0, 1].map(|k: usize| (made[k].handle, made[k].threads)), heap: 0, arguments: &[], size: 512, count: 36, first: 0, instances: 1, base: 0, indirect: false };
    for indirect in [false, true] {
        for (count, first, instances, base) in [(36, 0, 1, 0), (36, 0, 3, 0), (35, 0, 1, 0), (2, 0, 1, 0), (0, 0, 1, 0), (24, 0, 2, 2), (24, 3, 1, 0), (24, 4, 1, 0)] {
            let what = format!("indirect {indirect}, {count} from {first}, {instances} from {base}");
            let [old, new] = RectangleDraw { count, first, instances, base, indirect, ..draw }.pictures(m);
            let drawn = old[..old.len() / 2].chunks(4).filter(|p| p[0] != (-7.0f32).to_bits()).count();
            assert!(if count < 3 { drawn == 0 } else { drawn > 5000 }, "{what}: {drawn} pixels");
            let wrong = old.iter().zip(&new).filter(|(a, b)| a != b).count();
            assert_eq!(wrong, 0, "{what}: values that differ, of {drawn} pixels drawn");
        }
    }
    for p in made {
        m.release(p.handle);
    }
}

/// The title's rectangle program `name`, translated without and with
/// `Options::rect_vertices`, drawn both ways over made-up tiles; panics where
/// the pictures differ. The pixels each drew. (The tiled programs read: from
/// table `user[8]` at 5696 a screen's constants; from table `user[9]` a list
/// of tiles and more constants, or three textures of the tiles' depths.)
#[cfg(windows)]
pub(crate) fn rectangles_drawn_both_ways(name: &str, plain: &victory_shader::emit::HostShader, whole: &victory_shader::emit::HostShader) -> Vec<usize> {
    use victory_shader::emit::root::{ParamKind, Visibility, with_root_signature};
    let m = super::metal().expect("the bridge");
    let layout = crate::pipeline::layout::layout(&[(plain, Visibility::Vertex)], true, true);
    assert!(layout == crate::pipeline::layout::layout(&[(whole, Visibility::Vertex)], true, true), "{name}: they bind alike");
    let sign = |p: &[u8], v| with_root_signature(p, &layout.root.for_stage(v).serialize()).expect("root signature");
    let vertex = [plain, whole].map(|h| sign(&h.dxil, Visibility::Vertex));
    let geometry = victory_shader::emit::rectangle_gs(&plain.dxil).expect("the rectangle geometry shader");
    let pixel = sign(&victory_shader::emit::test_programs::rectangles_pixel(false), Visibility::Pixel);
    let mut targets = two_pictures();
    targets.colors[1] = 125;
    let made = [crate::metal::Program::Geometry { vertex: &vertex[0], geometry: &geometry }, crate::metal::Program::Vertex(&vertex[1])]
        .map(|p| m.render_pipeline(p, Some(&pixel), &targets, &[]).expect("pipeline"));
    // The heap (three words a descriptor: a buffer's address, a texture's
    // view, a buffer's bytes) and the buffers it shows.
    let (heap, data) = (m.new_buffer(1 << 16).expect("heap"), m.new_buffer(3 << 16).expect("data"));
    // SAFETY: both are ours, and the GPU is idle whenever they are written.
    let (slots, words) = unsafe { (std::slice::from_raw_parts_mut(heap.cpu as *mut [u64; 3], 2048), std::slice::from_raw_parts_mut(data.cpu as *mut u32, 3 << 14)) };
    let textured = ["72c739b61097456d", "25ebc92075b62822", "1d7b30217b395cd8", "1d2c970773ce2183"].contains(&name);
    let flags = std::env::var("VICTORY_METAL_MSC_FLAGS").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok());
    let kind = if flags.is_none_or(|f| f & 0x200 != 0) { crate::metal::texture::kind::TWO_ARRAY } else { crate::metal::texture::kind::TWO };
    let depths = crate::metal::texture::texture(crate::resource::test_texture_written(64, 64, 2)).expect("a texture");
    let view = depths.view((depths.format, kind, 0, 1, 0, 1, 0)).expect("a view");
    let raw = |at: u64| [data.gpu + (at << 16), 0, 1 << 16];
    let mut drawn = Vec::new();
    let mut random = 0x2468_1357u32;
    for (round, (wide, count, instances)) in [(20u32, 720, 1), (3, 6, 240), (4, 12, 60), (3, 432, 1), (3, 720, 2)].into_iter().enumerate() {
        let mut next = || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            random >> 12
        };
        // The textures, by the upload of random texels: masks of lights, as
        // the tiled lighting takes the first two, and depths, all finite.
        for w in words.iter_mut() {
            *w = (next() << 12 ^ next()) & 0xbfff_ffff;
        }
        let mut s = Stream::default();
        s.upload(data.handle, 0, 64 * 16, 64 * 64 * 16, depths.handle, 0, 0, [0; 3], [64, 64, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        // The screen's constants; the tiles; the other constants.
        let high = 240u32.div_ceil(wide).min(12);
        let [one, two] = [0x4000, 0x8000];
        let (per, up) = ((1.0 / wide as f32).to_bits(), (1.0 / high as f32).to_bits());
        words[..8].copy_from_slice(&[per, up, wide, high, high, wide, per, up]);
        for w in &mut words[one..two] {
            *w = next() % 20 | (next() % 12) << 16;
        }
        words[two + 17..two + 21].copy_from_slice(&[640f32, 384.0, 0.05, 0.083_333].map(f32::to_bits));
        slots.fill(raw(2));
        slots[178] = raw(0);
        slots[256] = raw(1);
        if textured {
            slots[256..268].fill([0, view.resource_id, 0]);
        }
        let mut user = [0u32; 16];
        user[8..12].copy_from_slice(&[0, 256 * 32, 240 + 7 * round as u32, round as u32 % 3]);
        let mut arguments = Vec::new();
        for p in &layout.root.params {
            match p.kind {
                ParamKind::Constants { dwords } => user[..dwords as usize].iter().for_each(|w| arguments.extend(w.to_le_bytes())),
                _ => {
                    arguments.resize(arguments.len().next_multiple_of(8), 0);
                    arguments.extend(data.gpu.to_le_bytes());
                }
            }
        }
        let pipelines = [0, 1].map(|k: usize| (made[k].handle, made[k].threads));
        for indirect in [false, true] {
            let draw = RectangleDraw { pipelines, heap: heap.handle, arguments: &arguments, size: 1024, count, first: 0, instances, base: 0, indirect };
            let [old, new] = draw.pictures(m);
            let wrong = old.iter().zip(&new).filter(|(a, b)| a != b).count();
            assert_eq!(wrong, 0, "{name}, round {round}, indirect {indirect}: values that differ");
            if !indirect {
                drawn.push(old.chunks(4).filter(|p| p[0] != (-7.0f32).to_bits()).count());
            }
        }
    }
    for h in [made[0].handle, made[1].handle, heap.handle, data.handle] {
        m.release(h);
    }
    drawn
}

#[cfg(victory_dxc_metal)]
const PAGES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-pages.dxil"));

/// Title memory at computed addresses, through the page table and pairs a
/// view heap's twin keeps (`super::pages`) for wraps made as the backend
/// makes them (`super::memory`), named where title buffers cover them:
/// pages-test.hlsl reads 64 dwords across a page boundary of a wrap the
/// table named when it was made, and writes each plus one into a wrap made
/// after it; reads of memory never wrapped, of a wrap no buffer covers, and
/// of a wrap gone, miss (and read the null view, which must not fault),
/// and writes there are dropped.
#[cfg(victory_dxc_metal)]
#[test]
fn title_memory_is_read_and_written_through_the_page_table() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "title_memory_is_read_and_written_through_the_page_table";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![
            Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All },
            Param { kind: ParamKind::Srv, register: 0, space: 2, visibility: Visibility::All },
        ],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(true),
    };
    let container = with_root_signature(PAGES, &layout.serialize()).expect("container");
    let pipeline = match m.compute_pipeline(&container) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let (read, written, never) = (Memory::new(1 << 20), Memory::new(1 << 16), Memory::new(1 << 16));
    // A recycled address can be covered by an earlier test's loose root
    // window even after VirtualFree. Keep the surrounding window private.
    let backing = Memory::new(32 << 20);
    let uncovered = pages::uncovered_test_page(backing.at as u64, backing.len as u64);
    let offset = (uncovered as usize - backing.at as usize) / 4;
    for (k, w) in read.words().iter_mut().enumerate() {
        *w = 1000 + k as u32;
    }
    backing.words()[offset..offset + (1 << 14)].fill(77);
    // Title buffers over `read` and `written`; none over `uncovered`.
    for m in [&read, &written] {
        pages::name_buffer(m.at as u64, m.len as u64);
    }
    memory::wrap(read.at as usize, read.len);
    memory::wrap(uncovered as usize, 1 << 16);
    let heap = crate::descriptor::metal::MetalHeap::new(false, 8).expect("a view heap twin");
    let (table, _) = heap.memory().expect("the twin's page table");
    memory::wrap(written.at as usize, written.len);
    let run = |from: u64, to: u64| {
        let mut arguments = Vec::new();
        for v in [from as u32, (from >> 32) as u32, to as u32, (to >> 32) as u32] {
            arguments.extend(v.to_le_bytes());
        }
        arguments.extend(table.to_le_bytes());
        let mut s = Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap.handle(), 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    };
    // Across the first page boundary of `read`.
    let from = read.at as u64 + 0x1_0000 - 0x80;
    run(from, written.at as u64);
    for (i, &w) in written.words()[..64].iter().enumerate() {
        assert_eq!(w, 1000 + (0x1_0000 - 0x80) / 4 + i as u32 + 1, "dword {i} read through the table");
    }
    run(never.at as u64, written.at as u64 + 0x100);
    let out = &written.words()[0x40..0x80];
    assert!(out.iter().all(|&w| w == 0xdead), "memory never wrapped misses: {:x?}", &out[..8]);
    // Wrapped, but no buffer covers it: reads miss, writes are dropped.
    run(uncovered, written.at as u64 + 0x300);
    let out = &written.words()[0xc0..0x100];
    assert!(out.iter().all(|&w| w == 0xdead), "memory no buffer covers misses: {:x?}", &out[..8]);
    run(from, uncovered);
    assert!(backing.words()[offset..offset + 64].iter().all(|&w| w == 77), "no write lands where no buffer covers");
    // Prove the wrap itself succeeded. Naming just this page must turn
    // the same miss into a read of 77, and releasing it must undo that.
    pages::name_buffer(uncovered, 1 << 16);
    run(uncovered, written.at as u64 + 0x400);
    pages::buffer_released(uncovered, 1 << 16);
    assert!(written.words()[0x100..0x140].iter().all(|&w| w == 78), "the same page when named must be readable");
    run(uncovered, written.at as u64 + 0x500);
    assert!(written.words()[0x140..0x180].iter().all(|&w| w == 0xdead), "releasing the name must restore the miss");
    memory::unwrap(read.at as usize, 0);
    run(from, written.at as u64 + 0x200);
    let out = &written.words()[0x80..0xc0];
    assert!(out.iter().all(|&w| w == 0xdead), "a wrap gone misses: {:x?}", &out[..8]);
    memory::unwrap(written.at as usize, 0);
    memory::unwrap(uncovered as usize, 0);
    for m in [&read, &written] {
        pages::buffer_released(m.at as u64, m.len as u64);
    }
    drop(heap);
    m.release(pipeline.handle);
}

#[cfg(victory_dxc_metal)]
const COUNT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-count.dxil"));

/// Indirect dispatches clamped on the GPU as the D3D12 path clamps them:
/// records 16 bytes apart in title memory, {3, 1, 1}, {70000, 70000, 1}
/// (past 2^20 groups: runs empty), {2, 2, 1}, {5, 1, 1}; with a count of 3
/// the last never runs. count-test.hlsl counts the groups that ran.
#[cfg(victory_dxc_metal)]
#[test]
fn indirect_dispatches_run_their_clamped_records_up_to_the_count() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "indirect_dispatches_run_their_clamped_records_up_to_the_count";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Uav, register: 0, space: 0, visibility: Visibility::All }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let container = with_root_signature(COUNT, &layout.serialize()).expect("container");
    let pipeline = match m.compute_pipeline(&container) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let memory = Memory::new(1 << 16);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    let words = memory.words();
    for (i, r) in [[3u32, 1, 1], [70000, 70000, 1], [2, 2, 1], [5, 1, 1]].iter().enumerate() {
        words[i * 4..i * 4 + 3].copy_from_slice(r);
    }
    let run = |count: Option<u32>| -> u32 {
        let words = memory.words();
        words[0x100 / 4] = count.unwrap_or(0);
        words[0x200 / 4] = 0;
        let counter = (w.gpu + 0x200).to_le_bytes();
        let mut s = Stream::default();
        let what = stream::Indirect::Dispatch { pipeline: pipeline.handle, threads: pipeline.threads, heaps: (0, 0), arguments: &counter };
        s.indirect(what, (w.handle, 0), 16, 4, count.map(|_| (w.handle, 0x100)), 1 << 20);
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        memory.words()[0x200 / 4]
    };
    assert_eq!(run(Some(3)), 3 + 4, "the first three records, the second run empty");
    assert_eq!(run(None), 3 + 4 + 5, "all four");
    assert_eq!(run(Some(0)), 0, "a count of 0 runs none");
    m.release(w.handle);
    m.release(pipeline.handle);
}

/// Each indirect dispatch's records are clamped into the command buffer's
/// scratch just before it runs; it must run what the clamp wrote, not what
/// the scratch held. 64 indirect dispatches a submit, a barrier apart (one
/// clamp each), of 1..=64 groups, then of twice that: the second submit
/// reuses the first's scratch, so a dispatch that read its arguments ahead
/// of its clamp runs the first submit's (or none) and the count is off. The
/// bridge's split (or, with VICTORY_METAL_CLAMP_NO_SPLIT=1, its barrier)
/// orders them; run the suite under both, and VICTORY_METAL_SERIAL_COMPUTE=0.
#[cfg(victory_dxc_metal)]
#[test]
fn clamped_indirect_dispatches_read_this_submits_records() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "clamped_indirect_dispatches_read_this_submits_records";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Uav, register: 0, space: 0, visibility: Visibility::All }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let container = with_root_signature(COUNT, &layout.serialize()).expect("container");
    let pipeline = match m.compute_pipeline(&container) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    const DISPATCHES: u32 = 64;
    const RECORDS: usize = 0x1000;
    let memory = Memory::new(1 << 16);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    let counter = (w.gpu + 0x200).to_le_bytes();
    for round in 0..8u32 {
        let scale = 1 + round % 2;
        let words = memory.words();
        for i in 0..DISPATCHES as usize {
            words[RECORDS / 4 + i * 4..RECORDS / 4 + i * 4 + 3].copy_from_slice(&[scale * (i as u32 + 1), 1, 1]);
        }
        words[0x200 / 4] = 0;
        let mut s = Stream::default();
        for i in 0..u64::from(DISPATCHES) {
            let what = stream::Indirect::Dispatch { pipeline: pipeline.handle, threads: pipeline.threads, heaps: (0, 0), arguments: &counter };
            s.indirect(what, (w.handle, RECORDS as u64 + 16 * i), 16, 1, None, 1 << 20);
            s.barrier();
        }
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let want = scale * DISPATCHES * (DISPATCHES + 1) / 2;
        assert_eq!(memory.words()[0x200 / 4], want, "round {round}: groups that ran");
    }
    m.release(w.handle);
    m.release(pipeline.handle);
}

#[cfg(victory_dxc_metal)]
const DRAW_FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-four.dxil"));

/// mac: what a render target's `MTLTextureUsage` costs a pass that loads and
/// stores it, on this GPU: Apple GPUs compress a texture losslessly only
/// when its usage has neither shader write nor pixel format views, and the
/// backend gives render targets both (`metal::texture::make`). Passes of
/// 1280x720 into four private RGBA16Float targets, each loaded, drawn over
/// whole (draw-test.hlsl's ps_four) and stored, 200 to a command buffer,
/// timed from commit to completion; usage render target and shader read
/// alone, with pixel format views, with shader write, with both. Flat
/// colour is the best case for compression, noise the worst. A measurement,
/// so ignored: `tools/macos/test-wine.sh -p victory-gpu render_target_usage_costs
/// -- --ignored --nocapture`.
#[cfg(victory_dxc_metal)]
#[test]
#[ignore = "a measurement of this GPU, not a check"]
fn render_target_usage_costs() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "render_target_usage_costs";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(DRAW_FOUR, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA16_FLOAT: u64 = 115;
    const PRIVATE: u64 = 2;
    const TRIANGLE: u64 = 3;
    const PASSES: usize = 200;
    const ROUNDS: usize = 3;
    let (width, height) = (1280u32, 720u32);
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    for i in 0..4 {
        targets.colors[i] = RGBA16_FLOAT;
        targets.blend[i] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
    }
    let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    // MTLTextureUsage: shader read 1, shader write 2, render target 4, pixel format view 0x10.
    let usages: [(&str, u64); 4] = [("RT|SR", 1 | 4), ("+PFV", 1 | 4 | 0x10), ("+SW", 1 | 2 | 4), ("both", 1 | 2 | 4 | 0x10)];
    let sets: Vec<[Handle; 4]> = usages
        .iter()
        .map(|&(_, usage)| {
            [0; 4].map(|_| {
                m.texture(TextureArgs {
                    kind: 2,
                    format: RGBA16_FLOAT,
                    width: u64::from(width),
                    height: u64::from(height),
                    usage,
                    storage: PRIVATE,
                    ..Default::default()
                })
                .expect("target")
                .handle
            })
        })
        .collect();
    // One command buffer of `passes` passes over `set`; `load` 0 loads, 1 clears.
    let run = |set: &[Handle; 4], colour: [f32; 4], load: u8, passes: usize| -> Duration {
        let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
        let mut s = Stream::default();
        for _ in 0..passes {
            let colors = set.map(|texture| (stream::Attachment { texture, load, ..Default::default() }, [0.0; 4]));
            s.pass(&colors, None, None, (width, height), 1, 1);
            s.render_pipeline(pipeline.handle, 0);
            s.raster(0, 0, 0, [0.0; 3], 0);
            s.viewports(&[[0.0, 0.0, width as f32, height as f32, 0.0, 1.0]]);
            s.scissors(&[[0, 0, width, height]]);
            s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
            s.draw(TRIANGLE, 0, 3, 1, 0);
            s.end_pass();
        }
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        let start = Instant::now();
        assert!(m.wait(serial, Duration::from_secs(30)) >= serial, "the GPU did not finish");
        let took = start.elapsed();
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        took
    };
    for (content, colour) in [("flat", [0.25f32, 0.5, 0.125, 0.0]), ("noise", [1.0f32, 0.0, 0.0, 1.0])] {
        let mut best = [Duration::MAX; 4];
        for set in &sets {
            run(set, colour, 1, 1);
            run(set, colour, 0, 20);
        }
        for round in 0..ROUNDS {
            for i in 0..sets.len() {
                // Each round in another order, so a drift of the clock or the heat falls on all.
                let v = (i + round) % sets.len();
                best[v] = best[v].min(run(&sets[v], colour, 0, PASSES));
            }
        }
        let line: Vec<String> = usages
            .iter()
            .zip(best)
            .map(|(&(label, _), d)| format!("{label} {:.1} us/pass", d.as_secs_f64() * 1e6 / PASSES as f64))
            .collect();
        println!("render target usage, {width}x{height} x4 RGBA16Float load+draw+store, {content}: {}", line.join(", "));
    }
    for set in &sets {
        for &t in set {
            m.release(t);
        }
    }
    m.release(pipeline.handle);
}

/// `Metal::promote` (`promote_texture`): every level and slice of the old
/// texture lands in the new one (a 2D array, a cube's six faces, a 3D
/// texture's depth at each level), and a stream recorded before the
/// promotion and submitted after it writes the new texture where it names
/// the old one or a view of it. Textures of different shapes are refused.
#[test]
fn a_promoted_texture_keeps_its_texels_and_takes_over_its_handles() {
    let Some(m) = bridge("a_promoted_texture_keeps_its_texels_and_takes_over_its_handles") else { return };
    const RGBA8: u64 = 70;
    const PRIVATE: u64 = 2;
    const STRIDE: u64 = 0x8000;
    let up = Memory::new(1 << 20);
    let down = Memory::new(1 << 20);
    let up_w = m.wrap(up.at, up.len).expect("wrap");
    let down_w = m.wrap(down.at, down.len).expect("wrap");
    // (MTLTextureType, width, height, depth, array length, levels, slices to copy)
    for (kind, width, height, depth, layers, levels, slices) in
        [(3u64, 64u32, 32u32, 1u32, 3u32, 3u32, 3u32), (5, 32, 32, 1, 1, 2, 6), (7, 32, 16, 8, 1, 3, 1)]
    {
        let make = |usage: u64| {
            m.texture(TextureArgs {
                kind,
                format: RGBA8,
                width: u64::from(width),
                height: u64::from(height),
                depth: u64::from(depth),
                layers: u64::from(layers),
                levels: u64::from(levels),
                usage,
                storage: PRIVATE,
                ..Default::default()
            })
            .expect("texture")
        };
        let (old, new) = (make(1 | 4), make(1 | 2 | 4 | 0x10));
        let size = |level: u32| {
            let d = if kind == 7 { (depth >> level).max(1) } else { 1 };
            [(width >> level).max(1), (height >> level).max(1), d]
        };
        let mut subresources = Vec::new();
        for level in 0..levels {
            for slice in 0..slices {
                subresources.push((level, slice));
            }
        }
        let mut s = Stream::default();
        for (i, &(level, slice)) in subresources.iter().enumerate() {
            let [w, h, d] = size(level);
            let bytes = (w * h * d * 4) as usize;
            let at = i * STRIDE as usize;
            up.bytes()[at..at + bytes].fill(1 + (level * 16 + slice) as u8);
            s.upload(up_w.handle, i as u64 * STRIDE, u64::from(w) * 4, u64::from(w * h) * 4, old.handle, level, slice, [0; 3], [w, h, d]);
        }
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        // A view of level 1, slice 1 of the 2D array, and the same of the new texture.
        let views = (kind == 3).then(|| {
            let view = |texture: Handle| {
                m.texture_view(ViewArgs { texture, format: RGBA8, kind: 2, level: 1, levels: 1, slice: 1, slices: 1, ..Default::default() })
                    .expect("view")
            };
            (view(old.handle), view(new.handle))
        });
        // Recorded before the promotion, submitted after it: writes through the old handles.
        let late = 0x7_0000u64;
        up.bytes()[late as usize..late as usize + 0x2000].fill(0xee);
        let mut before = Stream::default();
        match views {
            Some((ov, _)) => before.upload(up_w.handle, late, 32 * 4, 32 * 16 * 4, ov.handle, 0, 0, [0; 3], [32, 16, 1]),
            None => before.upload(up_w.handle, late, 4, 4, old.handle, 0, 0, [0; 3], [1, 1, 1]),
        }
        let mut pairs = vec![[old.handle, new.handle]];
        if let Some((ov, nv)) = views {
            pairs.push([ov.handle, nv.handle]);
        }
        let promoted = m.promote(old.handle, new.handle, &pairs).expect("promote");
        assert!(m.wait(promoted, Duration::from_secs(5)) >= promoted, "the GPU did not finish the copy");
        let serial = m.submit(&mut before).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        let mut s = Stream::default();
        for (i, &(level, slice)) in subresources.iter().enumerate() {
            let [w, h, d] = size(level);
            s.download(new.handle, level, slice, [0; 3], [w, h, d], down_w.handle, i as u64 * STRIDE, u64::from(w) * 4, u64::from(w * h) * 4);
        }
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        for (i, &(level, slice)) in subresources.iter().enumerate() {
            let [w, h, d] = size(level);
            let at = i * STRIDE as usize;
            let got = &down.bytes()[at..at + (w * h * d * 4) as usize];
            let want = 1 + (level * 16 + slice) as u8;
            let late_here = match views {
                Some(_) => (level, slice) == (1, 1),
                None => (level, slice) == (0, 0),
            };
            if late_here {
                assert_eq!(got[0], 0xee, "kind {kind}: the late write through the old handle missed the new texture");
                if views.is_some() {
                    assert!(got.iter().all(|&b| b == 0xee), "kind {kind}: the late write is partial");
                }
                assert!(got[4..].iter().all(|&b| b == want) || views.is_some(), "kind {kind}: level {level} slice {slice}");
            } else {
                assert!(got.iter().all(|&b| b == want), "kind {kind}: level {level} slice {slice} was not copied: {:x?}", &got[..8]);
            }
        }
        if let Some((ov, nv)) = views {
            m.release(ov.handle);
            m.release(nv.handle);
        }
        m.release(old.handle);
        m.release(new.handle);
    }
    // Shapes that differ are refused, and nothing is remapped.
    let a = m.texture(TextureArgs { kind: 2, format: RGBA8, width: 16, height: 16, usage: 1 | 4, storage: PRIVATE, ..Default::default() }).expect("texture");
    let b = m.texture(TextureArgs { kind: 2, format: RGBA8, width: 32, height: 16, usage: 1 | 2 | 4, storage: PRIVATE, ..Default::default() }).expect("texture");
    assert!(m.promote(a.handle, b.handle, &[[a.handle, b.handle]]).is_err(), "textures of two shapes were promoted");
    m.release(a.handle);
    m.release(b.handle);
    m.release(up_w.handle);
    m.release(down_w.handle);
}

/// Indirect draws, clamped before their render pass: records of
/// draw-test.hlsl's triangle blended additively, so the target shows how
/// many ran: 2 of 4 by their count, then 3 indexed ones of 4.
#[cfg(victory_dxc_metal)]
#[test]
fn indirect_draws_run_their_records_up_to_the_count() {
    use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
    let name = "indirect_draws_run_their_records_up_to_the_count";
    let Some(m) = bridge(name) else { return };
    let layout = RootLayout {
        params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::Pixel }],
        samplers: Vec::new(),
        flags: RootLayout::flags_for(false),
    };
    let vertex = with_root_signature(DRAW_VS, &layout.for_stage(Visibility::Vertex).serialize()).unwrap();
    let pixel = with_root_signature(DRAW_PS, &layout.for_stage(Visibility::Pixel).serialize()).unwrap();
    const RGBA8_UNORM: u64 = 70;
    let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    targets.colors[0] = RGBA8_UNORM;
    // One, one, add: each draw adds the colour.
    targets.blend[0] = blend_word(true, [1, 1, 0], [1, 1, 0], 15);
    let pipeline = match m.render_pipeline(crate::metal::Program::Vertex(&vertex), Some(&pixel), &targets, &[]) {
        Ok(p) => p,
        Err(e) if e.contains("VICTORY_MSC_LIB") => {
            println!("SKIPPED {name}: {e}");
            return;
        }
        Err(e) => panic!("pipeline: {e}"),
    };
    let memory = Memory::new(1 << 16);
    let w = m.wrap(memory.at, memory.len).expect("wrap");
    let words = memory.words();
    for i in 0..4 {
        // Draws 16 bytes apart; indexed draws 20 bytes apart from 0x100.
        words[i * 4..i * 4 + 4].copy_from_slice(&[3, 1, 0, 0]);
        words[0x100 / 4 + i * 5..0x100 / 4 + i * 5 + 5].copy_from_slice(&[3, 1, 0, 0, 0]);
    }
    words[0x300 / 4] = 2;
    words[0x304 / 4] = 3;
    // The indices, 16-bit, at 0x400.
    memory.bytes()[0x400..0x406].copy_from_slice(&[0, 0, 1, 0, 2, 0]);
    let colour = [0.125f32, 0.25, 0.0625, 0.25];
    let arguments: Vec<u8> = colour.iter().flat_map(|c| c.to_le_bytes()).collect();
    for (indexed, want) in [(false, [64u8, 128, 32, 128]), (true, [96, 191, 48, 191])] {
        let target = m
            .texture(TextureArgs { kind: 2, format: RGBA8_UNORM, width: 64, height: 64, usage: 1 | 4, storage: 0, ..Default::default() })
            .expect("target");
        let mut s = Stream::default();
        let attachment = stream::Attachment { texture: target.handle, load: 1, ..Default::default() };
        s.pass(&[(attachment, [0.0; 4])], None, None, (64, 64), 1, 1);
        s.render_pipeline(pipeline.handle, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
        s.scissors(&[[0, 0, 64, 64]]);
        s.args(stream::RenderStage::Fragment, (0, 0), &arguments);
        const TRIANGLE: u64 = 3;
        if indexed {
            let what = stream::Indirect::Indexed { primitive: TRIANGLE, wide: false, index: (w.handle, 0x400) };
            s.indirect(what, (w.handle, 0x100), 20, 4, Some((w.handle, 0x304)), 1 << 20);
        } else {
            s.indirect(stream::Indirect::Draw { primitive: TRIANGLE }, (w.handle, 0), 16, 4, Some((w.handle, 0x300)), 1 << 20);
        }
        s.end_pass();
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let mut pixels = vec![0u8; 64 * 64 * 4];
        m.texture_region(target.handle, false, (64, 64), pixels.as_mut_ptr(), 256);
        let wrong = pixels.chunks(4).filter(|p| p.iter().zip(want).any(|(&a, b)| a.abs_diff(b) > 1)).count();
        assert_eq!(wrong, 0, "indexed {indexed}: {wrong} of 4096 pixels are not {want:?}; the first is {:?}", &pixels[..4]);
        m.release(target.handle);
    }
    m.release(w.handle);
    m.release(pipeline.handle);
}

/// The title's GPU heaps are physical pages the runtime maps one 64 KiB
/// view of a section at a time into a placeholder (`xmem::map`). Whether
/// Metal takes one wrap over two such views side by side, and the GPU reads
/// both through it: if so, a run of mapped pages can be one GPU range.
#[test]
fn two_adjacent_mapped_views_are_one_wrap() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
        MapViewOfFile3, PAGE_NOACCESS, SEC_COMMIT, UnmapViewOfFile2, VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let Some(m) = bridge("two_adjacent_mapped_views_are_one_wrap") else { return };
    const PAGE: usize = 64 << 10;
    // SAFETY: a section, a placeholder split in two, a view in each half;
    // all ours.
    let (section, base) = unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, (2 * PAGE) as u32, std::ptr::null());
        assert!(!section.is_null());
        let base = VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0);
        assert!(!base.is_null());
        VirtualFree(base, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
        for k in 0..2 {
            let view = MapViewOfFile3(section, GetCurrentProcess(), base.cast::<u8>().add(k * PAGE).cast(), (k * PAGE) as u64, PAGE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
            assert_eq!(view.Value, base.cast::<u8>().add(k * PAGE).cast(), "view {k}");
        }
        (section, base.cast::<u8>())
    };
    // SAFETY: both views, mapped read-write.
    let words = unsafe { std::slice::from_raw_parts_mut(base.cast::<u32>(), 2 * PAGE / 4) };
    for (i, w) in words.iter_mut().enumerate() {
        *w = i as u32 ^ 0x5a5a_0000;
    }
    let one = m.wrap(base, 2 * PAGE);
    println!("one wrap over two mapped views: {}", if one.is_some() { "taken" } else { "refused" });
    if let Some(w) = one {
        // The GPU copies the last 4 KiB of each view into memory of ours.
        let out = Memory::new(PAGE);
        let o = m.wrap(out.at, out.len).expect("wrap the output");
        let mut s = Stream::default();
        s.copy((w.handle, (PAGE - 4096) as u64), (o.handle, 0), 4096);
        s.copy((w.handle, (2 * PAGE - 4096) as u64), (o.handle, 4096), 4096);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial);
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let got = out.words();
        let first = (PAGE - 4096) / 4;
        let second = (2 * PAGE - 4096) / 4;
        assert!((0..1024).all(|i| got[i] == words[first + i]), "the first view through the wrap");
        assert!((0..1024).all(|i| got[1024 + i] == words[second + i]), "the second view through the wrap");
        m.release(o.handle);
        m.release(w.handle);
    }
    // As the backend wraps them, a wrap per view; a range across both
    // takes a span over the two.
    for k in 0..2 {
        // SAFETY: inside our two views.
        memory::wrap(unsafe { base.add(k * PAGE) } as usize, PAGE);
    }
    let across = memory::translate(base as u64 + PAGE as u64 - 64, 128).expect("a span");
    assert!(across.left >= PAGE + 64, "the span holds both views: {} bytes left", across.left);
    memory::unwrap(base as usize, 2 * PAGE);
    // SAFETY: our views and placeholder, no longer used.
    unsafe {
        for k in 0..2 {
            UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: base.add(k * PAGE).cast() }, MEM_PRESERVE_PLACEHOLDER);
        }
        VirtualFree(base.cast(), 0, MEM_RELEASE);
        windows_sys::Win32::Foundation::CloseHandle(section);
    }
    assert!(one.is_some(), "Metal refused one wrap over two adjacent mapped views");
}

/// As [`two_adjacent_mapped_views_are_one_wrap`], with the views mapping
/// the section's pages out of order (page 1, then page 0), as the title
/// maps physical pages: one wrap over both must read each view's own page.
#[test]
fn a_wrap_over_views_of_pages_out_of_order_reads_each_page() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
        MapViewOfFile3, PAGE_NOACCESS, SEC_COMMIT, UnmapViewOfFile2, VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let Some(m) = bridge("a_wrap_over_views_of_pages_out_of_order_reads_each_page") else { return };
    const PAGE: usize = 64 << 10;
    // SAFETY: a section of two pages; a placeholder split in two; view k
    // shows section page 1 - k.
    let (section, base) = unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, (2 * PAGE) as u32, std::ptr::null());
        assert!(!section.is_null());
        let base = VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0);
        assert!(!base.is_null());
        VirtualFree(base, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
        for k in 0..2 {
            let view = MapViewOfFile3(section, GetCurrentProcess(), base.cast::<u8>().add(k * PAGE).cast(), ((1 - k) * PAGE) as u64, PAGE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
            assert_eq!(view.Value, base.cast::<u8>().add(k * PAGE).cast(), "view {k}");
        }
        (section, base.cast::<u8>())
    };
    // SAFETY: both views, mapped read-write: view 0 holds 0xa..., view 1 0xb....
    let words = unsafe { std::slice::from_raw_parts_mut(base.cast::<u32>(), 2 * PAGE / 4) };
    for (i, w) in words.iter_mut().enumerate() {
        *w = if i < PAGE / 4 { 0xa000_0000 } else { 0xb000_0000 } | i as u32;
    }
    let w = m.wrap(base, 2 * PAGE).expect("one wrap over both views");
    let out = Memory::new(PAGE);
    let o = m.wrap(out.at, out.len).expect("wrap the output");
    let mut s = Stream::default();
    s.copy((w.handle, 0), (o.handle, 0), 4096);
    s.copy((w.handle, PAGE as u64), (o.handle, 4096), 4096);
    let serial = m.submit(&mut s).expect("submit");
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial);
    assert_eq!(m.errors(), 0);
    let got = out.words();
    let (first, second) = (got[0], got[1024]);
    m.release(o.handle);
    m.release(w.handle);
    // SAFETY: our views and placeholder, no longer used.
    unsafe {
        for k in 0..2 {
            UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: base.add(k * PAGE).cast() }, MEM_PRESERVE_PLACEHOLDER);
        }
        VirtualFree(base.cast(), 0, MEM_RELEASE);
        windows_sys::Win32::Foundation::CloseHandle(section);
    }
    println!("first view read {first:#x}, second view read {second:#x}");
    assert_eq!(first, 0xa000_0000, "the first view's page through the wrap");
    assert_eq!(second, 0xb000_0000 | (PAGE / 4) as u32, "the second view's page through the wrap");
}

/// Title memory is reserved in large blocks and committed in parts. Metal
/// refuses a no-copy wrap over a reservation only partly committed (Wine
/// maps the rest with no access), which is why `memory` wraps each commit
/// on its own. If this starts to pass a wrap, whole reservations could be
/// wrapped instead.
#[test]
fn a_partly_committed_reservation_cannot_be_wrapped() {
    let Some(m) = bridge("a_partly_committed_reservation_cannot_be_wrapped") else { return };
    const LEN: usize = 4 << 20;
    // SAFETY: a fresh reservation of our own; its first MiB committed.
    let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
    assert!(!base.is_null());
    // SAFETY: inside our reservation.
    assert!(!unsafe { VirtualAlloc(base.cast(), 1 << 20, MEM_COMMIT, PAGE_READWRITE) }.is_null());
    let wrapped = m.wrap(base, LEN);
    if let Some(w) = wrapped {
        m.release(w.handle);
    }
    // The committed part alone can be wrapped.
    let part = m.wrap(base, 1 << 20).expect("the committed MiB");
    m.release(part.handle);
    // SAFETY: our reservation, no longer used.
    unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
    assert!(wrapped.is_none(), "Metal now wraps a partly committed reservation: whole reservations can be wrapped");
}

/// A title texture the title wrote itself is detiled into staging memory
/// and copied into its Metal texture; it is uploaded again only after its
/// memory changes, and at most once a frame.
#[test]
fn a_title_written_texture_is_uploaded_once_and_again_when_it_changes() {
    let Some(m) = bridge("a_title_written_texture_is_uploaded_once_and_again_when_it_changes") else { return };
    const RGBA8_UNORM: u32 = 28;
    let resource = crate::resource::test_texture(64, 64, RGBA8_UNORM, 1);
    let (memory, _) = crate::resource::texture_memory(resource).expect("title memory");
    // SAFETY: the texture's 64 x 64 x 4 bytes, linear.
    let texels = unsafe { std::slice::from_raw_parts_mut(memory.cast_mut(), 64 * 64 * 4) };
    for (i, b) in texels.iter_mut().enumerate() {
        *b = (i * 7 % 251) as u8;
    }
    let t = texture::texture(resource).expect("Metal texture");
    assert!(!t.target);
    let read_back = |t: &texture::MetalTexture, frame: u64| -> (bool, Vec<u8>) {
        let out = Memory::new(1 << 16);
        let w = m.wrap(out.at, out.len).unwrap();
        let mut s = Stream::default();
        let staging = t.refresh(frame, &mut s);
        s.download(t.handle, 0, 0, [0; 3], [64, 64, 1], w.handle, 0, 256, 256 * 64);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, Duration::from_secs(5)) >= serial);
        drop(staging);
        let bytes = out.bytes()[..64 * 64 * 4].to_vec();
        m.release(w.handle);
        (s.commands() > 1, bytes)
    };
    let (uploaded, bytes) = read_back(&t, 1);
    assert!(uploaded, "the first use uploads");
    assert_eq!(bytes, texels.to_vec(), "the Metal texture holds the title's texels");
    assert_eq!(m.errors(), 0);
    let (again, _) = read_back(&t, 1);
    assert!(!again, "once a frame");
    let (unchanged, _) = read_back(&t, 2);
    assert!(!unchanged, "not again while the memory is the same");
    texels[256] ^= 0xff;
    let (changed, bytes) = read_back(&t, 3);
    assert!(changed, "again once the memory changed");
    assert_eq!(bytes, texels.to_vec());
}

/// Wine implements `MEM_WRITE_WATCH` by mapping untouched pages Mach
/// `VM_PROT_READ` even though `VirtualQuery` reports `PAGE_READWRITE`.
/// Wrapping them without lifting Mach `VM_PROT_WRITE` faults on GPU stores;
/// `m.wrap` must open them so untouched write-watch pages accept GPU writes.
#[test]
fn wrap_opens_write_watch_pages_for_gpu_writes() {
    let Some(m) = bridge("wrap_opens_write_watch_pages_for_gpu_writes") else { return };
    const MEM_WRITE_WATCH: u32 = 0x0020_0000;
    const LEN: usize = 4 << 16;
    // SAFETY: fresh untouched write-watch allocation we own and release below.
    let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) }.cast::<u8>();
    assert!(!base.is_null());
    // Do NOT touch `base` from the CPU before wrapping!
    let w = m.wrap(base, LEN).expect("wrap write-watch allocation");
    let errors_before = m.errors();
    let mut s = Stream::default();
    s.fill(w.handle, 2 << 16, 1 << 16, 0x5a);
    let serial = m.submit(&mut s).expect("submit fill");
    assert!(m.wait(serial, Duration::from_secs(5)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), errors_before, "GPU write to untouched write-watch page must not error");
    // SAFETY: GPU finished writing page 2.
    let written = unsafe { std::slice::from_raw_parts(base.add(2 << 16), 1 << 16) };
    assert!(written.iter().all(|&b| b == 0x5a), "expected 0x5a across filled page, got {:?}", &written[..8]);
    m.release(w.handle);
    // SAFETY: ours, no longer used.
    unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
}

/// mac (`VICTORY_METAL_SKIP_DISPATCH`, the bridge's `skip_has`): whether a
/// pipeline's dispatches are left out is read from a table without the lock,
/// and says what the list walked under the lock says (the way it was found
/// until 20 December), after every listing and letting go: of handles that
/// share a slot, of one listed twice and let go once, of ones that went and
/// came back, and of 0 and 1, which the table keeps for its own marks.
#[test]
fn a_pipeline_whose_dispatches_are_left_out_is_found_without_the_lock_as_under_it() {
    let Some(m) = bridge("a_pipeline_whose_dispatches_are_left_out_is_found_without_the_lock_as_under_it") else { return };
    let ask = |op: u64, handle: u64| {
        let mut a = bridge::SkipTestArgs { op, handle, ..Default::default() };
        // SAFETY: the entry's struct.
        unsafe { m.bridge.call(Call::SkipTest, &mut a) };
        assert_eq!(a.fast, a.listed, "op {op} of {handle:#x}: the table and the list differ");
        a.fast == 1
    };
    // Odd numbers: no object's address, so no pipeline of another test's is one of them.
    let handle = |i: u64| (i << 16 | 0x8001).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut model = std::collections::HashMap::<u64, u32>::new();
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..6000u64 {
        let h = handle(next() % 300);
        match next() % 5 {
            // (Listed at most twice at once: 300 handles stay well inside the list's 1,024.)
            0 | 1 if model.get(&h).copied().unwrap_or(0) < 2 => {
                assert!(ask(0, h), "round {round}: listed and not found");
                *model.entry(h).or_default() += 1;
            }
            2 | 3 => {
                let left = model.get(&h).copied().unwrap_or(0).saturating_sub(1);
                assert_eq!(ask(1, h), left > 0, "round {round}: let go, {left} of it left in the list");
                if left == 0 {
                    model.remove(&h);
                } else {
                    model.insert(h, left);
                }
            }
            _ => assert_eq!(ask(2, h), model.contains_key(&h), "round {round}"),
        }
        // Another handle each round, listed or not.
        let other = handle(round % 300);
        assert_eq!(ask(2, other), model.contains_key(&other), "round {round}: {other:#x}");
    }
    // The marks' own values, and a handle never listed.
    for h in [0u64, 1] {
        assert!(!ask(2, h));
        assert!(ask(0, h));
        assert!(!ask(1, h));
    }
    assert!(!ask(2, handle(100_000)));
    // Nothing of this test's is left for the dispatches of another's.
    for (h, n) in model {
        for left in (0..n).rev() {
            assert_eq!(ask(1, h), left > 0);
        }
    }
}

/// mac (WinMac's #414, item 1, as it is with us): the bridge's scratch
/// buffer for a twin's copy into a depth texture grows when a larger copy
/// comes, and the one before was let go at once, though the command buffer
/// being encoded, which keeps no references, still named it for the smaller
/// copies before. Three copies of growing sizes in one submission (the
/// scratch grows at each the process has not yet seen) land whole, each read
/// back through the depth texture, and the GPU reports no error.
#[test]
fn a_depth_copys_scratch_that_grows_in_a_submission_keeps_the_copies_before() {
    use crate::metal::format::mtl::{DEPTH32_FLOAT, R32_UINT};
    let name = "a_depth_copys_scratch_that_grows_in_a_submission_keeps_the_copies_before";
    let Some(m) = bridge(name) else { return };
    let texture = |format: u64, side: u32, usage: u64| {
        m.texture(TextureArgs { kind: 2, format, width: u64::from(side), height: u64::from(side), usage, storage: 2, ..Default::default() })
            .expect("a texture")
    };
    // The bits of floats in [0.25, 1): a depth texture keeps them as they are.
    let texel = |side: u32, i: usize| (0.25 + ((i * 7 + side as usize) % 9973) as f32 / 13298.0).to_bits();
    let sides = [64u32, 1024, 1280];
    let mut s = Stream::default();
    let mut backs = Vec::new();
    for side in sides {
        let texels = (side * side) as usize;
        let (row, image) = (u64::from(side) * 4, u64::from(side * side) * 4);
        let (from, to) = (m.new_buffer(texels * 4).expect("a buffer"), m.new_buffer(texels * 4).expect("a buffer"));
        // SAFETY: the buffers are ours, `texels` words each, and the GPU has no work with them yet.
        unsafe {
            let words = std::slice::from_raw_parts_mut(from.cpu as *mut u32, texels);
            for (i, word) in words.iter_mut().enumerate() {
                *word = texel(side, i);
            }
            std::ptr::write_bytes(to.cpu as *mut u8, 0, texels * 4);
        }
        // The twin (words), the depth texture, and a twin to read the depth texture back through.
        let (twin, depth, back) = (texture(R32_UINT, side, 1 | 2), texture(DEPTH32_FLOAT, side, 1 | 4), texture(R32_UINT, side, 1 | 2));
        s.upload(from.handle, 0, row, image, twin.handle, 0, 0, [0; 3], [side, side, 1]);
        backs.push((side, twin, depth, back, to));
    }
    // All the copies into depth first, the smallest first: each larger one takes a larger scratch.
    for (side, twin, depth, ..) in &backs {
        s.sync_depth(2, twin.handle, depth.handle, *side, *side);
    }
    for (side, _, depth, back, to) in &backs {
        s.sync_depth(3, depth.handle, back.handle, *side, *side);
        s.download(back.handle, 0, 0, [0; 3], [*side, *side, 1], to.handle, 0, u64::from(*side) * 4, u64::from(side * side) * 4);
    }
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    for (side, .., to) in &backs {
        let texels = (side * side) as usize;
        // SAFETY: the GPU finished; the buffer holds `texels` words.
        let words = unsafe { std::slice::from_raw_parts(to.cpu as *const u32, texels) };
        let wrong = words.iter().enumerate().find(|&(i, &w)| w != texel(*side, i));
        assert_eq!(wrong, None, "{side}x{side}: the first texel that is not what was copied (its index, what was read)");
    }
}
