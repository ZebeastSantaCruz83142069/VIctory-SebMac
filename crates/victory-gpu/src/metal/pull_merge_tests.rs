//! `VICTORY_METAL_PULL_MERGE` on the GPU, through the bridge as the title's
//! streams go: the same pulled draws run one by one and in runs write the
//! same bytes to the scratch ring, and draw the same picture. Needs the
//! bridge (`tests.rs`), which reads its switches once, from the shell.

use std::time::Duration;

use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
use victory_shader::emit::{self, HostShader, Options, test_programs};

use super::stream::{Attachment, Indirect};
use super::*;
use crate::pipeline::layout::layout;

const THREADS: u64 = test_programs::MESH_THREADS as u64;
/// [`test_programs::mesh`]'s vertex in the ring: a position and an attribute.
const STRIDE: u64 = 32;
/// The bytes a draw of `groups` takes of the ring (`pull_prep`'s `need_of`).
pub(crate) fn need(groups: u64) -> u64 {
    if groups == 0 { 0 } else { groups * THREADS * (STRIDE + 12) + STRIDE }
}

/// A compute form as the pull variant has it, and where its root arguments
/// hold the user data, the record's address and the ring's.
struct Form {
    pipeline: Handle,
    threads: [u64; 3],
    vertex: Vec<u8>,
    bytes: usize,
    user_at: usize,
    record_at: usize,
    ring_at: usize,
}

/// The options of the runtime's Metal translation that bear on a compute
/// form: no view marks; `merged` for the form for a run.
fn form(m: &Metal, z: f32, merged: bool) -> Form {
    form_with(m, test_programs::mesh, z, Options { mesh_pull: true, mesh_pull_merged: merged, ..Options::default() })
}

/// A mesh program as [`form`]'s.
type MeshProgram = fn(f32, Options) -> Result<HostShader, victory_shader::ShaderError>;

/// [`form`] of `program` as `options` say.
fn form_with(m: &Metal, program: MeshProgram, z: f32, options: Options) -> Form {
    let host: HostShader = program(z, options).expect("translated");
    let (stride, vertex, dxil) = emit::pull_parts(&host.dxil).expect("a compute form");
    assert_eq!(u64::from(stride), STRIDE);
    let layout = layout(&[(&host, Visibility::All)], true, true);
    let container = with_root_signature(&dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
    let p = m.compute_pipeline(&container).expect("compute pipeline");
    assert_eq!(p.threads, [THREADS, 1, 1]);
    let (mut off, mut user_at, mut record_at, mut ring_at) = (0usize, None, None, None);
    for (index, param) in layout.root.params.iter().enumerate() {
        match param.kind {
            ParamKind::Constants { dwords } => {
                assert_eq!((layout.stages[0].user_data, dwords), (Some((index as u32, 4)), 4));
                user_at = Some(off);
                off += 16;
            }
            kind => {
                off = off.next_multiple_of(8);
                match kind {
                    ParamKind::Srv => record_at = Some(off),
                    ParamKind::Uav => ring_at = Some(off),
                    _ => panic!("{kind:?}"),
                }
                off += 8;
            }
        }
    }
    Form {
        pipeline: p.handle,
        threads: p.threads,
        vertex,
        bytes: off,
        user_at: user_at.expect("user data"),
        record_at: record_at.expect("the record"),
        ring_at: ring_at.expect("the ring"),
    }
}

#[derive(Clone, Copy)]
struct Draw {
    groups: u32,
    /// Groups in the stream, not in a buffer.
    direct: bool,
    /// Which of two pipelines of one program.
    pipe: usize,
    /// Arguments outside the user data.
    other: u64,
}

const fn d(groups: u32) -> Draw {
    Draw { groups, direct: false, pipe: 0, other: 0 }
}

const fn direct(groups: u32) -> Draw {
    Draw { direct: true, ..d(groups) }
}

/// Draw `i`'s user data: numbers whose sums and products are exact.
fn user(i: usize) -> [f32; 4] {
    [0.25, (i % 7) as f32 * 0.25 - 1.0, (i % 5) as f32 * 0.25 - 1.0, i as f32 + 1.0]
}

const RGBA32_FLOAT: u64 = 125;
const SIDE: u32 = 64;

struct Bench {
    m: &'static Metal,
    plain: [Form; 2],
    /// The merged form of the same program, and of one with another z,
    /// which tells where it ran.
    merged: Form,
    marked: Form,
    render: Handle,
    /// Stands in for the ring in the kernels' arguments.
    ring: SharedBuffer,
    args: SharedBuffer,
    target: Object,
    texels: SharedBuffer,
    /// Where the ring is taken next.
    cursor: std::sync::MutexGuard<'static, u64>,
}

/// Where the bridge's scratch ring is taken next, for who pulls draws in a
/// test: held while it does, and moved on by [`need`] of each draw.
pub(crate) fn ring_cursor() -> std::sync::MutexGuard<'static, u64> {
    static CURSOR: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    CURSOR.lock().unwrap_or_else(|e| e.into_inner())
}

const RING: u64 = 448 << 20;
const PLAIN_Z: f32 = 0.5;
const MARK_Z: f32 = 0.25;

impl Bench {
    fn new(m: &'static Metal) -> Bench {
        let plain = [form(m, PLAIN_Z, false), form(m, PLAIN_Z, false)];
        assert_ne!(plain[0].pipeline, plain[1].pipeline);
        let (merged, marked) = (form(m, PLAIN_Z, true), form(m, MARK_Z, true));
        for f in [&merged, &marked] {
            // The plain form's arguments fit it.
            assert_eq!(
                (f.bytes, f.user_at, f.record_at, f.ring_at, f.threads),
                (plain[0].bytes, plain[0].user_at, plain[0].record_at, plain[0].ring_at, plain[0].threads)
            );
        }
        let ring = Param {
            kind: ParamKind::Srv,
            register: u32::from(emit::PULL_RING),
            space: emit::ROOT_CBV_SPACE,
            visibility: Visibility::Vertex,
        };
        let vertex_root = RootLayout { params: vec![ring], samplers: Vec::new(), flags: RootLayout::flags_for(false) };
        let pixel_root = RootLayout { params: Vec::new(), samplers: Vec::new(), flags: RootLayout::flags_for(false) };
        let vertex = with_root_signature(&plain[0].vertex, &vertex_root.serialize()).expect("vertex program");
        let pixel = with_root_signature(&test_programs::pixel(), &pixel_root.serialize()).expect("pixel program");
        let mut targets = RenderTargets { samples: 1, topology: 3, ..Default::default() };
        targets.colors[0] = RGBA32_FLOAT;
        targets.blend[0] = blend_word(false, [1, 0, 0], [1, 0, 0], 15);
        let render = m.render_pipeline(Program::Vertex(&vertex), Some(&pixel), &targets, &[]).expect("render pipeline").handle;
        let target = m
            .texture(TextureArgs {
                kind: 2,
                format: RGBA32_FLOAT,
                width: u64::from(SIDE),
                height: u64::from(SIDE),
                usage: 1 | 4,
                storage: 0,
                ..Default::default()
            })
            .expect("target");
        Bench {
            m,
            plain,
            merged,
            marked,
            render,
            ring: m.new_buffer(RING as usize).expect("ring"),
            args: m.new_buffer(1 << 16).expect("arguments"),
            target,
            texels: m.new_buffer(1 << 16).expect("texels"),
            cursor: ring_cursor(),
        }
    }

    /// One pass of `draws` into `s` (`run`).
    fn record(&self, s: &mut Stream, draws: &[Draw], merged: Handle, own_ring: bool) {
        let args = self.args.cpu as *mut [u32; 4];
        let attachment = Attachment { texture: self.target.handle, load: 1, ..Default::default() };
        s.pass(&[(attachment, [0.0; 4])], None, None, (SIDE, SIDE), 1, 1);
        s.render_pipeline(self.render, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0]]);
        s.scissors(&[[0, 0, SIDE, SIDE]]);
        for (i, draw) in draws.iter().enumerate() {
            let f = &self.plain[draw.pipe];
            // The form's arguments, then a place for the ring's address
            // (where it is not to reach the program) and `other`.
            let mut bytes = vec![0u8; f.bytes + 16];
            for (k, v) in user(i).iter().enumerate() {
                bytes[f.user_at + 4 * k..][..4].copy_from_slice(&v.to_le_bytes());
            }
            let mut ring_at = f.ring_at;
            if !own_ring {
                bytes[f.ring_at..][..8].copy_from_slice(&self.ring.gpu.to_le_bytes());
                ring_at = f.bytes;
            }
            bytes[f.bytes + 8..].copy_from_slice(&draw.other.to_le_bytes());
            s.pull_args((0, 0), &bytes, f.record_at as u64, ring_at as u64, f.pipeline, STRIDE, f.threads, merged, (f.user_at as u64, 4), false);
            if draw.direct {
                s.draw_mesh([draw.groups, 1, 1], f.threads);
            } else {
                // SAFETY: the GPU is idle; the buffer holds 4096 records. An
                // empty draw's are (5, 0, 1): no group whatever x says.
                unsafe { args.add(i).write(if draw.groups == 0 { [5, 0, 1, 0] } else { [draw.groups, 1, 1, 0] }) };
                s.indirect(Indirect::Mesh { threads: f.threads }, (self.args.handle, 16 * i as u64), 16, 1, None, 1 << 20);
            }
        }
        s.end_pass();
    }

    /// One pass of `draws` indirect draws of `groups` thread groups of the
    /// compute form `f` ([`Bench::run`] of the bench's own). The first byte
    /// taken.
    fn run_form(&mut self, draws: usize, groups: u32, f: &Form, own_ring: bool) -> u64 {
        let args = self.args.cpu as *mut [u32; 4];
        let attachment = Attachment { texture: self.target.handle, load: 1, ..Default::default() };
        let mut s = Stream::default();
        s.pass(&[(attachment, [0.0; 4])], None, None, (SIDE, SIDE), 1, 1);
        s.render_pipeline(self.render, 0);
        s.raster(0, 0, 0, [0.0; 3], 0);
        s.viewports(&[[0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0]]);
        s.scissors(&[[0, 0, SIDE, SIDE]]);
        for i in 0..draws {
            let mut bytes = vec![0u8; f.bytes + 16];
            for (k, v) in user(i).iter().enumerate() {
                bytes[f.user_at + 4 * k..][..4].copy_from_slice(&v.to_le_bytes());
            }
            let mut ring_at = f.ring_at;
            if !own_ring {
                bytes[f.ring_at..][..8].copy_from_slice(&self.ring.gpu.to_le_bytes());
                ring_at = f.bytes;
            }
            s.pull_args((0, 0), &bytes, f.record_at as u64, ring_at as u64, f.pipeline, STRIDE, f.threads, 0, (f.user_at as u64, 4), false);
            // SAFETY: the GPU is idle; the buffer holds 4096 records.
            unsafe { args.add(i).write([groups, 1, 1, 0]) };
            s.indirect(Indirect::Mesh { threads: f.threads }, (self.args.handle, 16 * i as u64), 16, 1, None, 1 << 20);
        }
        s.end_pass();
        self.finish(s, draws as u64 * need(u64::from(groups)))
    }

    /// The target as [`Bench::run_form`] left it.
    fn texels(&self) -> Vec<[u32; 4]> {
        // SAFETY: the GPU finished; the buffer holds the texels.
        unsafe { std::slice::from_raw_parts(self.texels.cpu as *const [u32; 4], (SIDE * SIDE) as usize) }.to_vec()
    }

    /// Runs `draws` in one pass, each pulled, with `merged` as the pipeline
    /// for runs (0: none). `own_ring`: the kernels write to the bridge's
    /// ring and the pass draws them; else they write to `self.ring`. The
    /// first byte taken.
    fn run(&mut self, draws: &[Draw], merged: Handle, own_ring: bool) -> u64 {
        let mut s = Stream::default();
        self.record(&mut s, draws, merged, own_ring);
        self.finish(s, draws.iter().map(|d| need(u64::from(d.groups))).sum::<u64>())
    }

    /// Runs `s`, whose draws take `total` bytes of the ring, and brings the
    /// target back. The first byte taken.
    fn finish(&mut self, mut s: Stream, total: u64) -> u64 {
        s.download(
            self.target.handle,
            0,
            0,
            [0; 3],
            [SIDE, SIDE, 1],
            self.texels.handle,
            0,
            u64::from(SIDE) * 16,
            u64::from(SIDE * SIDE) * 16,
        );
        let from = *self.cursor;
        assert!(from + total <= RING, "the test's draws fit the ring without starting again");
        *self.cursor += total;
        // SAFETY: the GPU is idle; the range is the buffer's.
        unsafe { std::ptr::write_bytes((self.ring.cpu + from as usize) as *mut u8, 0x5a, total as usize) };
        let serial = self.m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(self.m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
        assert_eq!(self.m.errors(), 0, "a command buffer ended in an error");
        from
    }

    /// The dwords `draws` took of the ring at `from`, indices counted from
    /// that place instead of the ring's start.
    fn taken(&self, draws: &[Draw], from: u64) -> Vec<u32> {
        let total = draws.iter().map(|d| need(u64::from(d.groups))).sum::<u64>();
        // SAFETY: the GPU finished; the range is the buffer's.
        let mut words = unsafe { std::slice::from_raw_parts((self.ring.cpu + from as usize) as *const u32, total as usize / 4) }.to_vec();
        assert_eq!(from % STRIDE, 0);
        let mut at = 0u64;
        for draw in draws {
            let slots = u64::from(draw.groups) * THREADS;
            let indices = (at + slots * STRIDE) as usize / 4;
            for w in &mut words[indices..][..3 * slots as usize] {
                *w = w.wrapping_sub((from / STRIDE) as u32);
            }
            at += need(u64::from(draw.groups));
        }
        words
    }

    /// What `draws` are to write, with `z` per draw (untouched: 0x5a bytes).
    fn model(draws: &[Draw], z: impl Fn(usize) -> f32) -> Vec<u32> {
        let mut out = Vec::new();
        for (i, draw) in draws.iter().enumerate().filter(|(_, d)| d.groups != 0) {
            let first = (out.len() * 4) as u32 / STRIDE as u32;
            let [size, x, y, tint] = user(i);
            for g in 0..draw.groups {
                for t in 0..THREADS as u32 {
                    let v = [x + size * (t & 1) as f32, y + size * (t & 2) as f32, z(i), 1.0, tint, g as f32, t as f32, size];
                    out.extend(v.map(f32::to_bits));
                }
            }
            for g in 0..draw.groups {
                let first = first + g * THREADS as u32;
                for t in 0..THREADS as u32 {
                    out.extend([first + t, first + 1, first + 2]);
                }
            }
            out.extend([0x5a5a_5a5a; STRIDE as usize / 4]);
        }
        out
    }

    /// `draws` one by one, in runs, and in runs of the marked program:
    /// the first two write the model's bytes; the third shows that the
    /// draws in runs are those of `in_runs`.
    fn check(&mut self, name: &str, draws: &[Draw], in_runs: &[bool]) {
        assert_eq!(draws.len(), in_runs.len(), "{name}");
        let same = |got: &[u32], want: &[u32], what: &str| {
            assert_eq!(got.len(), want.len(), "{name}: {what}");
            if let Some(k) = (0..got.len()).find(|&k| got[k] != want[k]) {
                panic!("{name}: {what}: dword {k} of {} is {:#x}, not {:#x}", got.len(), got[k], want[k]);
            }
        };
        let want = Self::model(draws, |_| PLAIN_Z);
        let from = self.run(draws, 0, false);
        let plain = self.taken(draws, from);
        same(&plain, &want, "one by one");
        let from = self.run(draws, self.merged.pipeline, false);
        same(&self.taken(draws, from), &plain, "in runs");
        if want.len() < 1 << 22 {
            let from = self.run(draws, self.marked.pipeline, false);
            let marked = Self::model(draws, |i| if in_runs[i] { MARK_Z } else { PLAIN_Z });
            same(&self.taken(draws, from), &marked, "which draws ran in runs");
        }
    }

    /// The GPU's time for `passes` passes of `draws` in one command buffer,
    /// in ms (the bridge's ring).
    fn frame(&mut self, draws: &[Draw], passes: usize, merged: Handle) -> f64 {
        let mut s = Stream::default();
        for _ in 0..passes {
            self.record(&mut s, draws, merged, true);
        }
        let before = GPU_NS.load(Ordering::Relaxed);
        let serial = self.m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(self.m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
        // (The time is added by the buffer's handler, which may come after the event.)
        let start = std::time::Instant::now();
        while GPU_NS.load(Ordering::Relaxed) == before && start.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        (GPU_NS.load(Ordering::Relaxed) - before) as f64 * 1e-6
    }

    fn picture(&mut self, draws: &[Draw], merged: Handle) -> Vec<[f32; 4]> {
        self.run(draws, merged, true);
        // SAFETY: the GPU finished; the buffer holds the texels.
        unsafe { std::slice::from_raw_parts(self.texels.cpu as *const [f32; 4], (SIDE * SIDE) as usize) }.to_vec()
    }
}

/// The draws' kernels run in runs where the switch (and the window of
/// `VICTORY_METAL_AB`) says, and write what they write one by one.
fn cases(merging: bool) {
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    let all = |n: usize| vec![merging; n];
    b.check("two draws", &[d(1), d(1)], &all(2));
    b.check("one draw", &[d(3)], &[false]);
    b.check("empty first, between and last", &[d(0), d(2), d(0), d(0), d(3), d(1), d(0)], &all(7));
    b.check("empty ones alone", &[d(0), d(0), d(0)], &all(3));
    b.check("direct and indirect", &[direct(2), d(3), direct(0), direct(1), d(0), d(2)], &all(6));
    let other = |pipe| Draw { pipe, ..d(2) };
    b.check(
        "two pipelines",
        &[d(1), d(2), other(1), other(1), other(1), d(4), other(1), d(1), d(1)],
        &[merging, merging, merging, merging, merging, false, false, merging, merging],
    );
    let args = |other| Draw { other, ..d(2) };
    b.check("other arguments", &[args(1), args(1), args(2), args(3), args(3)], &[merging, merging, false, merging, merging]);
    let many: Vec<Draw> = (0..128).map(|i| d([1, 0, 3, 2, 0, 7][i % 6])).collect();
    b.check("128 draws", &many, &all(128));
    let many: Vec<Draw> = (0..129).map(|i| d([2, 0, 1][i % 3])).collect();
    let mut runs = all(129);
    runs[128] = false;
    b.check("129 draws", &many, &runs);
    let many: Vec<Draw> = (0..300).map(|i| d([0, 1, 5, 0][i % 4])).collect();
    b.check("300 draws", &many, &all(300));
    // More than 65535 groups in a run (`merge_runs` cuts its sum there).
    b.check("a long grid", &[d(30_000), d(0), d(30_000), d(6_001)], &all(4));
    let draws: Vec<Draw> = (0..40).map(|i| d([1, 0, 2][i % 3])).collect();
    let (alone, runs) = (b.picture(&draws, 0), b.picture(&draws, b.merged.pipeline));
    let drawn = alone.iter().filter(|t| t[0] != 0.0).count();
    assert!(drawn > 500, "{drawn} texels drawn");
    assert!(alone == runs, "the pictures differ");
}

/// With `VICTORY_METAL_PULL_MERGE=1` in the shell's environment (the bridge
/// reads that one: what a process sets for its child does not reach it), runs
/// are merged; without it, or in the first window of `VICTORY_METAL_AB=merge`,
/// none is. Run it with the switch, also beside
/// `VICTORY_METAL_MESH_PULL_AHEAD=1` and `VICTORY_METAL_MESH_PULL_SORT=1`.
#[test]
fn pulled_draws_in_runs_write_what_they_write_one_by_one() {
    if metal().is_none() || std::env::var_os("VICTORY_MSC_LIB").is_none() {
        println!("SKIPPED pulled_draws_in_runs_write_what_they_write_one_by_one: no Metal bridge or converter");
        return;
    }
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    let merging = is("VICTORY_METAL_PULL_MERGE", "1") && !is("VICTORY_METAL_AB", "merge");
    println!("pulled draws: runs merged: {merging}");
    cases(merging);
}

/// `VICTORY_METAL_PULL_ONCE`: the compute form that writes each primitive
/// once (`Options::mesh_pull_once`) leaves in the ring, byte for byte, what
/// the plain form does, and draws its picture, for programs whose threads
/// all export one, whose odd threads branch past the export or stand
/// outside EXEC at it (theirs is the group's first vertex thrice) or have an
/// export of their own, with a loop before it and with it in a loop. (The
/// ring is filled with other bytes before each run, so a primitive no way
/// writes would show.)
#[test]
fn a_form_that_writes_each_primitive_once_leaves_the_plain_forms_ring() {
    if metal().is_none() || std::env::var_os("VICTORY_MSC_LIB").is_none() {
        println!("SKIPPED a_form_that_writes_each_primitive_once_leaves_the_plain_forms_ring: no Metal bridge or converter");
        return;
    }
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    const GROUPS: u32 = 3;
    const DRAWS: usize = 8;
    let slots = u64::from(GROUPS) * THREADS;
    // Of each draw: the first vertex's number in the ring, the vertices'
    // bits less it, and the indices less it.
    let ring = |b: &Bench, from: u64| -> Vec<(Vec<u32>, Vec<[u32; 3]>)> {
        (0..DRAWS as u64)
            .map(|i| {
                let first = (from + i * need(u64::from(GROUPS))).div_ceil(STRIDE);
                let vertices = b.ring.cpu + (first * STRIDE) as usize;
                let indices = b.ring.cpu + ((first + slots) * STRIDE) as usize;
                // SAFETY: the GPU finished; the ranges are the draw's vertices and indices in the buffer.
                let (vertices, indices) = unsafe {
                    (
                        std::slice::from_raw_parts(vertices as *const u32, (slots * STRIDE / 4) as usize),
                        std::slice::from_raw_parts(indices as *const [u32; 3], slots as usize),
                    )
                };
                (vertices.to_vec(), indices.iter().map(|t| t.map(|k| k.wrapping_sub(first as u32))).collect())
            })
            .collect()
    };
    // With the odd threads' last two indices; none: they export nothing.
    for (name, program, odd) in [
        ("all", test_programs::mesh as MeshProgram, Some([1, 2])),
        ("a branch", test_programs::mesh_branching_past_the_primitive, None),
        ("a guard", test_programs::mesh_guarding_the_primitive, None),
        ("either side", test_programs::mesh_with_a_primitive_on_either_side, Some([2, 1])),
        ("a far branch", test_programs::mesh_branching_far_past_the_primitive, None),
        ("after a loop", test_programs::mesh_looping_before_the_primitive, Some([1, 2])),
        ("in a loop", test_programs::mesh_looping_over_the_primitive, Some([1, 2])),
    ] {
        let plain_options = Options { mesh_pull: true, ..Options::default() };
        let plain = form_with(m, program, PLAIN_Z, plain_options);
        let once = form_with(m, program, PLAIN_Z, Options { mesh_pull_once: true, ..plain_options });
        assert_eq!(
            (once.bytes, once.user_at, once.record_at, once.ring_at, once.threads, &once.vertex),
            (plain.bytes, plain.user_at, plain.record_at, plain.ring_at, plain.threads, &plain.vertex),
            "{name}: the plain form's arguments and vertex program fit it"
        );
        // 1. The pictures, from the bridge's ring.
        b.run_form(DRAWS, GROUPS, &plain, true);
        let want = b.texels();
        b.run_form(DRAWS, GROUPS, &once, true);
        assert!(want == b.texels(), "{name}: the picture");
        assert!(want.iter().filter(|t| t[0] != 0).count() > 100, "{name}: something is drawn");
        // 2. The bytes, in a ring of ours.
        let from = b.run_form(DRAWS, GROUPS, &plain, false);
        let want = ring(&b, from);
        let from = b.run_form(DRAWS, GROUPS, &once, false);
        let got = ring(&b, from);
        for (i, (want, got)) in want.iter().zip(&got).enumerate() {
            assert!(want.0 == got.0, "{name}, draw {i}: the vertices");
            for (t, (want, got)) in want.1.iter().zip(&got.1).enumerate() {
                let group = (t as u64 / THREADS * THREADS) as u32;
                let says = match if t % 2 == 1 { odd } else { Some([1, 2]) } {
                    Some([b, c]) => [group + t as u32 % THREADS as u32, group + b, group + c],
                    None => [group; 3],
                };
                assert_eq!((want, got), (&says, &says), "{name}, draw {i}, thread {t}: plain and once");
            }
        }
    }
}

/// Copies beside compute work and pulled draws, one after another in one
/// stream: each pass's records are copied into the one place all of them read
/// theirs from, just before it, and what its kernels wrote is copied out just
/// after it; every fourth pass follows another at once with the same records,
/// so that its prep opens its own encoder (where a copy left one open before a
/// pass, the prep goes there and the kernels have one of their own). Run it
/// with `VICTORY_METAL_PULL_ONE_ENC=1` and
/// `VICTORY_METAL_COPIES_IN_COMPUTE=1` together, each alone, and without: both
/// move the encoders' boundaries the order hangs on.
#[test]
fn copies_between_pulled_passes_keep_their_order() {
    if metal().is_none() || std::env::var_os("VICTORY_MSC_LIB").is_none() {
        println!("SKIPPED copies_between_pulled_passes_keep_their_order: no Metal bridge or converter");
        return;
    }
    const PASSES: usize = 24;
    const DRAWS: usize = 12;
    let m = metal().expect("the bridge");
    let b = &mut Bench::new(m);
    let (staged, kept, marks) = (m.new_buffer(1 << 16).expect("a buffer"), m.new_buffer(64 << 20).expect("a buffer"), m.new_buffer(1 << 16).expect("a buffer"));
    // (Its lines say which path was taken after five seconds: 600 rounds.)
    let rounds = std::env::var("VICTORY_TEST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    for round in 0..rounds {
        let merged = if round % 2 == 0 { 0 } else { b.merged.pipeline };
        // (The fourth of each four draws what the third does.)
        let again = |p: usize| p % 4 == 3;
        let passes: Vec<Vec<Draw>> = (0..PASSES).map(|p| if again(p) { p - 1 } else { p }).map(|p| (0..DRAWS).map(|i| d([1, 0, 3, 2, 5][(i * (p + 1) + round) % 5])).collect()).collect();
        let total = |draws: &[Draw]| draws.iter().map(|d| need(u64::from(d.groups))).sum::<u64>();
        // (The ring starts again where the bridge's does: `pull_prep`.)
        let first = *b.cursor;
        if first + passes.iter().map(|p| total(p)).sum::<u64>() > RING {
            break;
        }
        let mut s = Stream::default();
        let (mut from, mut at) = (first, 0);
        let mut places = Vec::new();
        for (p, draws) in passes.iter().enumerate() {
            for (i, draw) in draws.iter().enumerate() {
                // SAFETY: the GPU is idle; inside the 64 KiB.
                unsafe { (staged.cpu as *mut [u32; 4]).add(p * DRAWS + i).write([draw.groups, 1, 1, 0]) };
            }
            if !again(p) {
                // (A dispatch of the bridge's own: an open compute encoder.)
                s.clear_uav(0, marks.handle, 4 * p as u64, 1 | 1 << 32, 0, [p as u32 + 1, 0, 0, 0]);
                s.barrier();
                s.copy((staged.handle, (16 * DRAWS * p) as u64), (b.args.handle, 0), (16 * DRAWS) as u64);
                if p % 3 == 0 {
                    s.barrier();
                }
            }
            b.record(&mut s, draws, merged, false);
            let bytes = total(draws);
            places.push((from, at, bytes));
            (from, at) = (from + bytes, at + bytes);
            if p + 1 < PASSES && again(p + 1) {
                continue;
            }
            if p % 3 != 1 {
                s.barrier();
            }
            if p % 2 == 0 {
                s.clear_uav(0, marks.handle, 4096 + 4 * p as u64, 1 | 1 << 32, 0, [p as u32 + 1, 0, 0, 0]);
                s.barrier();
            }
            for &(from, at, bytes) in &places[if again(p) { p - 1 } else { p }..] {
                s.copy((b.ring.handle, from), (kept.handle, at), bytes);
            }
        }
        assert!(from <= RING && at <= 64 << 20);
        *b.cursor = from;
        // SAFETY: the GPU is idle; the buffers' ranges. The records the passes
        // read are there once copied alone.
        unsafe {
            std::ptr::write_bytes(b.args.cpu as *mut u8, 0, 16 * DRAWS);
            std::ptr::write_bytes((b.ring.cpu + first as usize) as *mut u8, 0x5a, (from - first) as usize);
            std::ptr::write_bytes(kept.cpu as *mut u8, 0x77, at as usize);
        }
        let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
        assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        for (p, (draws, (from, at, bytes))) in passes.iter().zip(places).enumerate() {
            // SAFETY: the GPU is done; what was copied there.
            let mut got = unsafe { std::slice::from_raw_parts((kept.cpu + at as usize) as *const u32, bytes as usize / 4) }.to_vec();
            let mut place = 0;
            for draw in draws {
                let slots = u64::from(draw.groups) * THREADS;
                for w in &mut got[(place + slots * STRIDE) as usize / 4..][..3 * slots as usize] {
                    *w = w.wrapping_sub((from / STRIDE) as u32);
                }
                place += need(u64::from(draw.groups));
            }
            let want = Bench::model(draws, |_| PLAIN_Z);
            assert_eq!(got.len(), want.len());
            if let Some(k) = (0..got.len()).find(|&k| got[k] != want[k]) {
                panic!("round {round}, pass {p}: dword {k} of {} is {:#x}, not {:#x}", got.len(), got[k], want[k]);
            }
        }
    }
    for h in [staged, kept, marks] {
        m.release(h.handle);
    }
}

/// `VICTORY_METAL_AB=merge` over its windows (`pull_say`, five seconds
/// each): every pass runs wholly one by one or wholly in runs, with the
/// right bytes in the ring, and both halves come, A first, in turn.
#[test]
#[ignore = "22 seconds; needs VICTORY_METAL_PULL_MERGE=1 VICTORY_METAL_AB=merge"]
fn the_halves_of_an_ab_run_take_turns() {
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    let draws = [d(0), d(2), direct(1), d(0), d(3), d(1), direct(2), d(0)];
    let [alone, runs] = [PLAIN_Z, MARK_Z].map(|z| Bench::model(&draws, |_| z));
    let (mut halves, mut steps) = (Vec::new(), 0u32);
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(22) {
        let from = b.run(&draws, b.marked.pipeline, false);
        let took = b.taken(&draws, from);
        let half = if took == alone {
            'A'
        } else {
            assert!(took == runs, "step {steps}: neither half's bytes");
            'B'
        };
        if halves.last().is_none_or(|&(h, _)| h != half) {
            halves.push((half, start.elapsed().as_millis()));
        }
        steps += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("{steps} steps; halves from (ms): {halves:?}");
    assert!(halves.len() >= 3 && halves[0].0 == 'A', "both changes came");
}

/// Run alone with VICTORY_METAL_MESH_PULL_SORT=1 and VICTORY_METAL_AB=sort.
/// The first two passes alternate pipelines 512 times each. The three
/// sorted passes set two pipelines each. Check the bridge's mesh pull
/// line for 2,560 commands in five passes and 1,030 pipeline sets. A
/// fallback to draw order would leave the picture unchanged too.
#[test]
#[ignore = "isolated Metal test, 5 s for the mesh pull counters, needs VICTORY_METAL_AB=sort"]
fn sorted_pull_preserves_geometry_and_pixels() {
    assert_eq!(std::env::var("VICTORY_METAL_AB").as_deref(), Ok("sort"));
    assert_eq!(std::env::var("VICTORY_METAL_MESH_PULL_SORT").as_deref(), Ok("1"));
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    let z = [PLAIN_Z, MARK_Z];
    let programs = z.map(|depth| {
        form_with(m, test_programs::mesh, depth, Options { mesh_pull: true, mesh_pull_once: true, ..Options::default() })
    });
    for old in std::mem::replace(&mut b.plain, programs) {
        m.release(old.pipeline);
    }
    assert_ne!(b.plain[0].pipeline, b.plain[1].pipeline);
    let draws: Vec<_> = (0..512)
        .map(|i| Draw { pipe: i % 2, direct: i % 3 == 0, ..d(1 + (i % 5) as u32) })
        .collect();
    let want = Bench::model(&draws, |i| z[draws[i].pipe]);
    let capture = |b: &mut Bench| {
        let from = b.run(&draws, 0, false);
        assert!(b.taken(&draws, from) == want, "vertices or indices changed");
        b.run(&draws, 0, true);
        let image = b.texels();
        assert!(image.iter().filter(|pixel| pixel[0] != 0).count() > 500);
        image
    };
    let plain = capture(&mut b);
    for _ in 0..64 {
        // SAFETY: no window is attached. The bridge only advances the A/B half.
        unsafe { m.bridge.call(Call::Present, &mut PresentArgs::default()) };
    }
    assert!(capture(&mut b) == plain, "sorting changed the rendered pixels");
    // The completion handler reports every five seconds. One more
    // sorted pass triggers that report and waits for the handler.
    std::thread::sleep(Duration::from_millis(5100));
    assert!(b.frame(&draws, 1, 0) > 0.0, "missing completion");
    assert_eq!(m.errors(), 0);
}

/// The bridge's "ab frames" line for a switch whose halves are blocks of 64
/// presents: each half's frame time, frames of over 100 ms and the longest.
/// Nothing is checked here (the line goes to the bridge's stderr): the first
/// line after 5 s is to say, for 192 presents with a pulled draw each, A
/// frames 128 with 1 over 100 ms, the longest about 150 ms, and B frames 64
/// with 2 over 100 ms, the longest about 250 ms.
#[test]
#[ignore = "6 seconds, read by eye; needs VICTORY_METAL_AB=skip (or another of the bridge's by frames); alone, with --nocapture"]
fn the_ab_frames_line_has_each_halfs_slow_frames() {
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    let start = std::time::Instant::now();
    for i in 0..192 {
        // Presents 0..64 and 128..192 are of half A, 64..128 of half B.
        let slow = match i {
            10 => 150,
            70 => 250,
            90 => 120,
            _ => 0,
        };
        std::thread::sleep(Duration::from_millis(slow));
        // (No window here: the bridge counts the frame and turns the half.)
        let mut shown = PresentArgs::default();
        // SAFETY: the entry's struct.
        unsafe { m.bridge.call(Call::Present, &mut shown) };
        b.run(&[d(1)], 0, false);
    }
    println!("192 presents in {:.1} s", start.elapsed().as_secs_f64());
    // The command buffer whose completed handler says the line.
    std::thread::sleep(Duration::from_millis(5200).saturating_sub(start.elapsed()));
    b.run(&[d(1)], 0, false);
    std::thread::sleep(Duration::from_millis(200));
}

/// A pulled draw a step, for other tests that need the bridge's mesh pull
/// windows to go on (`pull_say`).
pub(crate) struct Pulled(Bench);

impl Pulled {
    pub(crate) fn new(m: &'static Metal) -> Pulled {
        Pulled(Bench::new(m))
    }

    pub(crate) fn step(&mut self) {
        self.0.run(&[d(1)], 0, false);
    }
}

/// What the runs save out of the game: a frame's worth of passes (40 of 110
/// draws, a third of them of no group, the pipeline changing every few
/// draws), one by one and in runs in turn. Says the medians of the time from
/// the submission to its end, with `groups` in a draw that has any.
#[test]
#[ignore = "a measurement"]
fn what_runs_save() {
    let m = metal().expect("the bridge");
    let mut b = Bench::new(m);
    for (groups, run) in [(1u32, 6usize), (4, 6), (16, 6), (4, 2), (4, 1), (4, 110)] {
        let draws: Vec<Draw> =
            (0..110).map(|i| Draw { pipe: i / run % 2, ..d(if i % 3 == 1 { 0 } else { groups }) }).collect();
        let mut took = [Vec::new(), Vec::new()];
        for round in 0..60 {
            for half in [round % 2, 1 - round % 2] {
                let ms = b.frame(&draws, 40, if half == 1 { b.merged.pipeline } else { 0 });
                if round >= 10 {
                    took[half].push(ms);
                }
            }
        }
        let [alone, runs] = took.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        });
        println!("groups {groups}, {run} draws a pipeline: one by one {alone:.3} ms, in runs {runs:.3} ms ({:+.3}) a frame of 4400 draws", runs - alone);
    }
}
