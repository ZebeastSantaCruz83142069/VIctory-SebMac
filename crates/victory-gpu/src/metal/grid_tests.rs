//! `VICTORY_METAL_CONSERVATIVE_GRID` on the GPU, as the title sorts its lights
//! into cells: triangles drawn into no target through the geometry program that
//! stands in for conservative rasterization (`emit::conservative_gs`) reach
//! every cell they touch, those too that reach behind the camera. Needs the
//! bridge (`tests.rs`).

use std::time::Duration;

use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
use victory_shader::emit::touched_reference::Random;
use victory_shader::emit::{self, Culled, test_programs};

use super::*;

/// The title's grid at 1280x720: a cell for 32x32 pixels.
const ACROSS: usize = 40;
const DOWN: usize = 23;
const TRIANGLES: usize = 3072;
const STRIDE: usize = test_programs::CELL_STRIDE as usize;
const BYTES: usize = TRIANGLES * ACROSS * DOWN * 4;

type Triangle = [[f64; 4]; 3];

/// In every third a corner or two are behind the camera.
fn triangle(r: &mut Random, i: usize) -> Triangle {
    let mut one = |low: f64, high: f64| f64::from(r.between(low as f32, high as f32));
    let size = 2f64.powf(one(-7.0, 1.0));
    let middle = [one(-1.1, 1.1), one(-1.1, 1.1)];
    let behind = if i % 3 == 0 { 1 + i / 3 % 2 } else { 0 };
    [0, 1, 2].map(|k| {
        let w = one(0.3, 30.0);
        let at = [middle[0] + size * one(-1.0, 1.0), middle[1] + size * one(-1.0, 1.0)];
        if k < behind {
            let w = -one(0.05, 4.0);
            return [one(-4.0, 4.0), one(-4.0, 4.0), 0.5 * w, w].map(|v| f64::from(v as f32));
        }
        [at[0] * w, at[1] * w, 0.5 * w, w].map(|v| f64::from(v as f32))
    })
}

/// Which way it turns as the camera sees it: above zero counter-clockwise
/// with y up.
fn turning([a, b, c]: &Triangle) -> f64 {
    let minor = |i: usize, j: usize| b[i] * c[j] - b[j] * c[i];
    a[0] * minor(1, 3) - a[1] * minor(0, 3) + a[3] * minor(0, 1)
}

/// The cells of points all over the triangle.
fn touched(t: &Triangle) -> Vec<usize> {
    const STEPS: usize = 96;
    let mut cells = vec![false; ACROSS * DOWN];
    for i in 0..=STEPS {
        for j in 0..=STEPS - i {
            let (u, v) = (i as f64 / STEPS as f64, j as f64 / STEPS as f64);
            let p = [0, 1, 3].map(|c| t[0][c] * (1.0 - u - v) + t[1][c] * u + t[2][c] * v);
            if p[2] < 1.0e-3 {
                continue;
            }
            let at = [(p[0] / p[2] + 1.0) * 0.5 * ACROSS as f64, (1.0 - p[1] / p[2]) * 0.5 * DOWN as f64];
            // (A point on the line between two cells is either's.)
            if at.iter().any(|v| (v - v.round()).abs() < 1.0e-3) {
                continue;
            }
            if (0.0..ACROSS as f64).contains(&at[0]) && (0.0..DOWN as f64).contains(&at[1]) {
                cells[at[1] as usize * ACROSS + at[0] as usize] = true;
            }
        }
    }
    (0..cells.len()).filter(|&c| cells[c]).collect()
}

/// How often each cell of each triangle's board ran the pixel program.
fn draw(m: &Metal, triangles: &[Triangle], pipeline: RenderPipeline, geometry: bool, cull: u64) -> Vec<u32> {
    let vertices = m.new_buffer((triangles.len() * 3 * STRIDE).next_multiple_of(65536)).expect("vertices");
    let marks = m.new_buffer(BYTES.next_multiple_of(65536)).expect("marks");
    let mut words = Vec::new();
    for (i, t) in triangles.iter().enumerate() {
        for corner in t {
            words.extend(corner.map(|v| (v as f32).to_bits()));
            words.push(i as u32);
        }
    }
    // SAFETY: both buffers are this function's and as large; the GPU has not seen them.
    unsafe {
        std::ptr::copy_nonoverlapping(words.as_ptr(), vertices.cpu as *mut u32, words.len());
        std::ptr::write_bytes(marks.cpu as *mut u8, 0, BYTES);
    }
    let mut s = Stream::default();
    let (width, height) = (ACROSS as u32, DOWN as u32);
    s.pass(&[], None, None, (width, height), 1, 1);
    s.viewports(&[[0.0, 0.0, ACROSS as f32, DOWN as f32, 0.0, 1.0]]);
    s.scissors(&[[0, 0, width, height]]);
    s.render_pipeline(pipeline.handle, 0);
    // (Counter-clockwise triangles are the front ones; depth is not clipped, as in the title's state.)
    s.raster(if geometry { 0 } else { cull }, 1, 0, [0.0; 3], 1);
    let first = if geometry { stream::RenderStage::Object } else { stream::RenderStage::Vertex };
    s.args(first, (0, 0), &vertices.gpu.to_le_bytes());
    s.args(stream::RenderStage::Fragment, (0, 0), &marks.gpu.to_le_bytes());
    let count = triangles.len() as u32 * 3;
    if geometry {
        s.draw_geometry(pipeline.threads, None, count, 1, 0, 0, 0);
    } else {
        s.draw(3, 0, count, 1, 0);
    }
    s.end_pass();
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    // SAFETY: the GPU finished; the range is the buffer's.
    let counts = unsafe { std::slice::from_raw_parts(marks.cpu as *const u32, BYTES / 4) }.to_vec();
    m.release(vertices.handle);
    m.release(marks.handle);
    counts
}

#[test]
fn volumes_reach_every_cell_they_touch() {
    let name = "volumes_reach_every_cell_they_touch";
    let Some(m) = metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
        println!("SKIPPED {name}: no Metal bridge or converter");
        return;
    };
    let root = |kind, slot: u8, visibility| {
        let params = vec![Param { kind, register: u32::from(slot), space: emit::ROOT_CBV_SPACE, visibility }];
        RootLayout { params, samplers: Vec::new(), flags: RootLayout::flags_for(false) }.serialize()
    };
    let vertex = with_root_signature(&test_programs::cell_vertex(), &root(ParamKind::Srv, emit::PULL_RING, Visibility::Vertex)).expect("vertex program");
    let pixel = test_programs::cell_pixel(ACROSS as u32, DOWN as u32);
    assert!(emit::only_flat_inputs(&pixel), "the pixel program reads its triangle's own values only");
    let pixel = with_root_signature(&pixel, &root(ParamKind::Uav, 0, Visibility::Pixel)).expect("pixel program");
    let formats = RenderTargets { samples: 1, topology: 3, ..Default::default() };
    let make = |program: Program<'_>| m.render_pipeline(program, Some(&pixel), &formats, &[]).expect("render pipeline");
    let plain = make(Program::Vertex(&vertex));
    let mut r = Random(0x2545_F491_4F6C_DD1D);
    let triangles: Vec<Triangle> = (0..TRIANGLES).map(|i| triangle(&mut r, i)).collect();
    let own = [ACROSS as u32, DOWN as u32];
    for (culled, cull, size) in [(Culled::None, 0, own), (Culled::Front, 1, own), (Culled::Back, 2, own), (Culled::Front, 1, emit::SMALLEST_GRID)] {
        let geometry = emit::conservative_gs(&vertex, culled, true, size).expect("the grid's geometry program");
        let grid = make(Program::Geometry { vertex: &vertex, geometry: &geometry });
        let with = draw(m, &triangles, grid, true, cull);
        let without = draw(m, &triangles, plain, false, cull);
        let (mut cells, mut lost, mut left_out, mut ran, mut ran_before) = (0, 0, 0, 0u64, 0u64);
        for (i, t) in triangles.iter().enumerate() {
            let board = |counts: &[u32]| counts[i * ACROSS * DOWN..(i + 1) * ACROSS * DOWN].to_vec();
            let (with, without) = (board(&with), board(&without));
            ran += with.iter().map(|&n| u64::from(n)).sum::<u64>();
            ran_before += without.iter().map(|&n| u64::from(n)).sum::<u64>();
            let turns = turning(t);
            // (Which way one turns that has next to no area is nobody's to say.)
            let extent: f64 = t.iter().flat_map(|c| [c[0], c[1], c[3]]).map(f64::abs).fold(0.0, f64::max);
            if turns.abs() < 1.0e-6 * extent.powi(3) {
                continue;
            }
            let shown = match culled {
                Culled::None => true,
                Culled::Front => turns < 0.0,
                Culled::Back => turns > 0.0,
            };
            if !shown {
                assert!(with.iter().chain(&without).all(|&n| n == 0), "triangle {i}, {t:?}, turns away and is drawn ({culled:?})");
                left_out += 1;
                continue;
            }
            for cell in touched(t) {
                cells += 1;
                lost += usize::from(without[cell] == 0);
                assert!(with[cell] > 0, "triangle {i}, {t:?}, misses cell {}, {}", cell % ACROSS, cell / ACROSS);
            }
            // No cell far from one in front of the camera.
            if t.iter().all(|c| c[3] > 0.0) {
                let range = |axis: usize, cells: f64, sign: f64| {
                    let of = |c: &[f64; 4]| (sign * c[axis] / c[3] + 1.0) * 0.5 * cells;
                    let (low, high) = t.iter().map(of).fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
                    let more = 0.51 * cells / f64::from(size[axis]) + 0.01;
                    (low - more, high + more)
                };
                let (x, y) = (range(0, ACROSS as f64, 1.0), range(1, DOWN as f64, -1.0));
                for (cell, _) in with.iter().enumerate().filter(|&(_, &n)| n > 0) {
                    let at = [(cell % ACROSS) as f64 + 0.5, (cell / ACROSS) as f64 + 0.5];
                    assert!((x.0..x.1).contains(&at[0]) && (y.0..y.1).contains(&at[1]), "triangle {i}, {t:?}, reaches cell {at:?}");
                }
            }
        }
        println!("{culled:?}, by half a pixel of {size:?}: {cells} cells touched, {lost} of them lost without the geometry program; {left_out} triangles left out; the pixel program ran {ran} times, {ran_before} without");
        assert!(cells > 10_000 && lost > 1_000, "the triangles tell the two apart");
        assert!(culled == Culled::None || left_out > 1_000);
        m.release(grid.handle);
    }
    m.release(plain.handle);
}
