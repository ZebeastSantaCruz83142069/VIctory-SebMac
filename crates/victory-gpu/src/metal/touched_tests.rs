//! `VICTORY_METAL_CONSERVATIVE` on the GPU, through the bridge as the title's
//! streams go: a pulled draw through the vertex program of conservative draws
//! covers the pixels its triangles touch and few others beside their corners,
//! with the values of their planes there. Needs the bridge (`tests.rs`).

use std::time::Duration;

use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
use victory_shader::emit::touched_reference::{HEIGHT, Random, WIDTH, centre, how, places, plane, reaches, triangle, within};
use victory_shader::emit::{self, test_programs};

use super::pull_merge_tests::ring_cursor;
use super::stream::Attachment;
use super::*;

const SLOTS: u32 = 2 * test_programs::MESH_THREADS;
const STRIDE: u32 = test_programs::COPIED_STRIDE;
/// A draw's bytes in [`Bench::source`] and, but for a vertex, in the ring.
const DRAW_BYTES: usize = (SLOTS * (STRIDE + 12)) as usize;
const RGBA32_FLOAT: u64 = 125;
/// The targets are a board of viewports, a draw each. (A multiple of four, so
/// that the ring stands where `pull_merge_tests` can go on.)
const ACROSS: usize = 16;
const DOWN: usize = 16;
const DRAWS: usize = ACROSS * DOWN;
/// What the targets are cleared to.
const EMPTY: f32 = -99.0;

/// A triangle and what its corners carry.
struct Drawn {
    clip: [[f32; 4]; 3],
    values: [[f32; 4]; 3],
    flat: [[u32; 2]; 3],
}

/// What [`test_programs::ring_writer`] copies: `d` as primitive `prim` of
/// [`SLOTS`], its corners at vertices `prim` and the two after it. Every other
/// primitive is one vertex thrice, as the title's culled ones are.
fn slots(d: &Drawn, prim: u32) -> Vec<u32> {
    let mut words = vec![0u32; DRAW_BYTES / 4];
    let indices = (SLOTS * STRIDE + 12 * prim) as usize / 4;
    for k in 0..3 {
        let vertex = (prim + k as u32) % SLOTS;
        let at = (vertex * STRIDE) as usize / 4;
        for c in 0..4 {
            words[at + c] = d.clip[k][c].to_bits();
            words[at + 4 + c] = d.values[k][c].to_bits();
        }
        words[at + 8..at + 10].copy_from_slice(&d.flat[k]);
        words[indices + k] = vertex;
    }
    words
}

struct Bench {
    m: &'static Metal,
    /// Stands in for a mesh program's compute form.
    compute: ComputePipeline,
    conservative: Handle,
    plain: Handle,
    source: SharedBuffer,
    targets: [Handle; 2],
    texels: SharedBuffer,
}

impl Bench {
    fn new(m: &'static Metal) -> Bench {
        let root = |params: Vec<Param>| RootLayout { params, samplers: Vec::new(), flags: RootLayout::flags_for(false) }.serialize();
        let param = |kind, slot: u8, visibility| Param { kind, register: u32::from(slot), space: emit::ROOT_CBV_SPACE, visibility };
        let all = Visibility::All;
        let three = [param(ParamKind::Srv, 0, all), param(ParamKind::Srv, emit::PULL_RECORD, all), param(ParamKind::Uav, emit::PULL_RING, all)];
        let compute = with_root_signature(&test_programs::ring_writer(SLOTS), &root(three.to_vec())).expect("compute program");
        let compute = m.compute_pipeline(&compute).expect("compute pipeline");
        let pixel = with_root_signature(&test_programs::copied_pixel(), &root(Vec::new())).expect("pixel program");
        let mut formats = RenderTargets { samples: 1, topology: 3, ..Default::default() };
        for k in 0..2 {
            formats.colors[k] = RGBA32_FLOAT;
            formats.blend[k] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
        }
        let render = |vertex: &[u8], root: &[u8]| {
            let vertex = with_root_signature(vertex, root).expect("vertex program");
            m.render_pipeline(Program::Vertex(&vertex), Some(&pixel), &formats, &[]).expect("render pipeline").handle
        };
        let plain = test_programs::copied_vertex();
        let touched = emit::touched_vertex(&plain, Some(&pixel), false).expect("the vertex program of conservative draws");
        let target = || {
            let (width, height) = ((ACROSS * WIDTH) as u64, (DOWN * HEIGHT) as u64);
            m.texture(TextureArgs { kind: 2, format: RGBA32_FLOAT, width, height, usage: 1 | 4, storage: 0, ..Default::default() }).expect("a target").handle
        };
        Bench {
            m,
            compute,
            conservative: render(&touched, &emit::touched_root().serialize()),
            plain: render(&plain, &root(vec![param(ParamKind::Srv, emit::PULL_RING, Visibility::Vertex)])),
            source: m.new_buffer((DRAWS * DRAW_BYTES).next_multiple_of(65536)).expect("source"),
            targets: [target(), target()],
            texels: m.new_buffer(2 * Self::TARGET_BYTES).expect("texels"),
        }
    }

    const TARGET_BYTES: usize = DRAWS * WIDTH * HEIGHT * 16;

    /// The two targets' texels at pixel (`x`, `y`) of draw `i`'s viewport.
    fn at(texels: &[[[f32; 4]; 2]], i: usize, x: usize, y: usize) -> [[f32; 4]; 2] {
        texels[(i / ACROSS * HEIGHT + y) * ACROSS * WIDTH + i % ACROSS * WIDTH + x]
    }

    /// The pass of [`Bench::draw`] over what is in [`Bench::source`].
    fn pass(&self, s: &mut Stream, cull: u64, conservative: impl Fn(usize) -> bool) {
        let (width, height) = ((ACROSS * WIDTH) as u32, (DOWN * HEIGHT) as u32);
        let colors = self.targets.map(|texture| (Attachment { texture, load: 1, ..Default::default() }, [EMPTY; 4]));
        s.pass(&colors, None, None, (width, height), 1, 1);
        s.scissors(&[[0, 0, width, height]]);
        for i in 0..DRAWS {
            let touched = conservative(i);
            s.render_pipeline(if touched { self.conservative } else { self.plain }, 0);
            // (Front faces turn counter-clockwise; depth outside 0 to 1 is not clipped.)
            s.raster(cull, 1, 0, [0.0; 3], 1);
            let at = [(i % ACROSS * WIDTH) as f32, (i / ACROSS * HEIGHT) as f32];
            s.viewports(&[[at[0], at[1], WIDTH as f32, HEIGHT as f32, 0.0, 1.0]]);
            let mut arguments = [0u8; 24];
            arguments[..8].copy_from_slice(&(self.source.gpu + (i * DRAW_BYTES) as u64).to_le_bytes());
            s.pull_args((0, 0), &arguments, 8, 16, self.compute.handle, u64::from(STRIDE), self.compute.threads, 0, (0, 0), touched);
            s.draw_mesh([SLOTS / test_programs::MESH_THREADS, 1, 1], self.compute.threads);
        }
        s.end_pass();
    }

    /// Draws `board` in one pass, each in its own viewport, those that
    /// `conservative` names as conservative draws and the others as plain
    /// pulled ones. The targets' texels, by pixel.
    fn draw(&self, board: &[Drawn], cull: u64, conservative: impl Fn(usize) -> bool) -> Vec<[[f32; 4]; 2]> {
        assert_eq!(board.len(), DRAWS);
        let (width, height) = ((ACROSS * WIDTH) as u32, (DOWN * HEIGHT) as u32);
        for (i, d) in board.iter().enumerate() {
            let words = slots(d, i as u32 % SLOTS);
            // SAFETY: the GPU is idle; `DRAW_BYTES` a draw, inside the buffer.
            unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), (self.source.cpu + i * DRAW_BYTES) as *mut u32, words.len()) };
        }
        let mut s = Stream::default();
        self.pass(&mut s, cull, conservative);
        for (k, &t) in self.targets.iter().enumerate() {
            s.download(t, 0, 0, [0; 3], [width, height, 1], self.texels.handle, (k * Self::TARGET_BYTES) as u64, u64::from(width) * 16, Self::TARGET_BYTES as u64);
        }
        // (Who else pulls draws in a test has to know where the ring stands.)
        let mut cursor = ring_cursor();
        *cursor += (DRAWS * (DRAW_BYTES + STRIDE as usize)) as u64;
        let serial = self.m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(self.m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
        assert_eq!(self.m.errors(), 0, "a command buffer ended in an error");
        drop(cursor);
        // SAFETY: the GPU finished; the ranges are the buffer's.
        let of = |k: usize| unsafe { std::slice::from_raw_parts((self.texels.cpu + k * Self::TARGET_BYTES) as *const [f32; 4], Self::TARGET_BYTES / 16) };
        std::iter::zip(of(0), of(1)).map(|(a, b)| [*a, *b]).collect()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        for h in [self.conservative, self.plain, self.source.handle, self.targets[0], self.targets[1], self.texels.handle] {
            self.m.release(h);
        }
    }
}

fn board(r: &mut Random) -> Vec<Drawn> {
    let one = |i: usize| {
        let mut clip = triangle(r, i % 4 != 0);
        for c in &mut clip {
            c[2] = r.between(0.2, 0.8) * c[3];
        }
        let values = [0; 3].map(|_| [0; 4].map(|_| r.between(-8.0, 8.0)));
        Drawn { clip, values, flat: [0, 1, 2].map(|k| [i as u32 * 4 + k, 1000 + k]) }
    };
    (0..DRAWS).map(one).collect()
}

fn bench(test: &str) -> Option<Bench> {
    if metal().is_none() || std::env::var_os("VICTORY_MSC_LIB").is_none() {
        println!("SKIPPED {test}: no Metal bridge or converter");
        return None;
    }
    metal().map(Bench::new)
}

#[test]
fn a_conservative_draw_covers_the_pixels_its_triangles_touch() {
    let Some(b) = bench("a_conservative_draw_covers_the_pixels_its_triangles_touch") else { return };
    let mut r = Random(0x2545_F491_4F6C_DD1D);
    let (mut touched, mut by_centres, mut values, mut stretched, mut beside) = ([0, 0], 0, 0, 0, 0);
    for round in 0..8 {
        let drawn = board(&mut r);
        // As the wires are, without the triangles that turn away, in every
        // second round.
        let cull = if round % 2 == 0 { 0 } else { 2 };
        let conservative = b.draw(&drawn, cull, |_| true);
        let plain = b.draw(&drawn, cull, |_| false);
        for (i, d) in drawn.iter().enumerate() {
            let own = places(d.clip);
            let turning = (own[1][0] - own[0][0]) * (own[2][1] - own[0][1]) - (own[1][1] - own[0][1]) * (own[2][0] - own[0][0]);
            let Some(extended) = how(d.clip) else { continue };
            stretched += usize::from(!extended);
            for (x, y) in (0..WIDTH * HEIGHT).map(|k| (k % WIDTH, k / WIDTH)) {
                let [attribute, rest] = Bench::at(&conservative, i, x, y);
                let there = attribute[0] != EMPTY;
                by_centres += usize::from(Bench::at(&plain, i, x, y)[0][0] != EMPTY);
                let at = centre(x, y);
                let (near, deep) = (reaches(own, at), within(d.clip, at));
                // (The rasterizer has corners on a grid of 1/256 of a pixel.)
                if near.abs() < 0.02 || deep.abs() < 0.02 {
                    continue;
                }
                let what = || format!("round {round}, draw {i}, pixel {x}, {y}: {:?}, into which it reaches by {near}, {deep} within", d.clip);
                assert!(deep > 0.0 || near < 0.0, "{}", what());
                assert_eq!(there, deep > 0.0 && (cull == 0 || turning > 0.0), "{}", what());
                if !there {
                    continue;
                }
                beside += usize::from(near < 0.0);
                touched[usize::from(turning > 0.0)] += usize::from(near > 0.0);
                assert_eq!([rest[0], rest[1]], [(i * 4) as f32, 1000.0], "{}: the first corner's integers", what());
                if !extended {
                    continue;
                }
                for c in 0..4 {
                    let of = |at| plane(d.clip, d.values.map(|v| v[c]), at);
                    let [value, depth] = of(at);
                    // What a step of the corners' grid changes of them.
                    let steps = [[1.0, 0.0], [0.0, 1.0]].map(|[x, y]| of([at[0] + x / 128.0, at[1] + y / 128.0]));
                    let near = |got: f32, want: f64, k: usize| {
                        let step = steps.iter().map(|s| (s[k] - want).abs()).sum::<f64>();
                        (f64::from(got) - want).abs() <= 1.0e-3 * (1.0 + want.abs()) + step
                    };
                    assert!(near(attribute[c], value, 0), "{}: value {c} is {}, not {value}", what(), attribute[c]);
                    assert!(!(0.0..=1.0).contains(&depth) || near(rest[2], depth, 1), "{}: the depth is {}, not {depth}", what(), rest[2]);
                    values += 1;
                }
            }
        }
    }
    let all = touched[0] + touched[1];
    println!(
        "{all} pixels touched ({} of triangles that turn away), {by_centres} by their centres, {beside} beside; {values} values; {stretched} triangles stretched",
        touched[0]
    );
    assert!(all > by_centres + 35_000 && touched[0] > 20_000 && values > 100_000 && stretched > 100 && beside * 40 < all);
}

/// What it costs, out of the game: 16 passes of 256 draws of a wire of 62
/// triangles, a tenth to half a pixel thick, with the plain vertex program and
/// with that of conservative draws. Says the medians of the time from the
/// submission to its end.
#[test]
#[ignore = "a measurement"]
fn what_conservative_draws_cost() {
    let Some(b) = bench("what_conservative_draws_cost") else { return };
    let mut r = Random(0x2545_F491_4F6C_DD1D);
    for i in 0..DRAWS {
        // A strip along a line across the viewport and beyond, its vertices on
        // the wire's two sides in turn: primitive `k` has the three from `k`.
        let mut words = vec![0u32; DRAW_BYTES / 4];
        let (from, to, thick) = (r.between(-0.9, 0.9), r.between(-0.9, 0.9), r.between(0.1, 0.5) / HEIGHT as f32);
        for v in 0..SLOTS as usize {
            let part = v as f32 / (SLOTS - 1) as f32;
            let at = v * STRIDE as usize / 4;
            let y = from + (to - from) * part + if v % 2 == 0 { thick } else { -thick };
            for (c, value) in [2.4 * part - 1.2, y, 0.5, 1.0, part, y, 1.0, 0.0].into_iter().enumerate() {
                words[at + c] = value.to_bits();
            }
        }
        for k in 0..SLOTS as usize {
            let at = (SLOTS * STRIDE) as usize / 4 + 3 * k;
            let last = SLOTS as usize - 3;
            words[at..at + 3].copy_from_slice(&if k <= last { [k as u32, k as u32 + 1, k as u32 + 2] } else { [0; 3] });
        }
        // SAFETY: the GPU is idle; `DRAW_BYTES` a draw, inside the buffer.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), (b.source.cpu + i * DRAW_BYTES) as *mut u32, words.len()) };
    }
    const PASSES: usize = 16;
    let mut took = [Vec::new(), Vec::new()];
    for round in 0..30 {
        for half in [round % 2, 1 - round % 2] {
            let mut s = Stream::default();
            for _ in 0..PASSES {
                b.pass(&mut s, 0, |_| half == 1);
            }
            let mut cursor = ring_cursor();
            *cursor += (PASSES * DRAWS * (DRAW_BYTES + STRIDE as usize)) as u64;
            let start = std::time::Instant::now();
            let serial = b.m.submit(&mut s).expect("a stream");
            assert!(b.m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
            drop(cursor);
            if round >= 5 {
                took[half].push(start.elapsed().as_secs_f64() * 1e3);
            }
        }
    }
    let [plain, conservative] = took.map(|mut v| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    });
    let triangles = PASSES * DRAWS * (SLOTS as usize - 2);
    println!("{triangles} triangles of wires in {} draws: {plain:.2} ms plain, {conservative:.2} ms conservative ({:+.2})", PASSES * DRAWS, conservative - plain);
}

/// Conservative and plain pulled draws in turn in one pass: each draws what
/// it draws among its own kind.
#[test]
fn conservative_and_plain_pulled_draws_share_a_pass() {
    let Some(b) = bench("conservative_and_plain_pulled_draws_share_a_pass") else { return };
    let drawn = board(&mut Random(0x9E37_79B9_7F4A_7C15));
    let [conservative, plain, mixed] = [2, 0, 1].map(|share: usize| b.draw(&drawn, 0, |i| i * share % 2 == 1 || share == 2));
    let mut different = 0;
    for i in 0..DRAWS {
        let own = if i % 2 == 1 { &conservative } else { &plain };
        for (x, y) in (0..WIDTH * HEIGHT).map(|k| (k % WIDTH, k / WIDTH)) {
            let bits = |t: &[[[f32; 4]; 2]]| Bench::at(t, i, x, y).map(|c| c.map(f32::to_bits));
            assert_eq!(bits(&mixed), bits(own), "draw {i}, pixel {x}, {y}");
            different += usize::from(bits(&conservative) != bits(&plain));
        }
    }
    assert!(different > 10_000, "{different} pixels tell the two apart");
}
