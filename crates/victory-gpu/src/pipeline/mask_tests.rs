//! mac: `VICTORY_LOD_MASK_ALL=1` on the GPU, through a pipeline as a title's
//! is made: the variant a depth-only pipeline gets for its draws under a
//! sample mask leaves depth where the mask keeps a pixel and nowhere else.
//! Needs the bridge (`metal/tests.rs`).

use std::time::{Duration, Instant};

use victory_shader::emit::{Options, USER_LOD_MASK, test_programs};
use victory_shader::native::RootType;
use windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT;

use super::*;
use crate::metal::TextureArgs;
use crate::metal::stream::{Attachment, RenderStage, Stream};

const SIDE: u32 = 8;
const Z: f32 = 0.5;

/// A pipeline of a mesh program and nothing else, over the depth alone.
fn depth_only() -> Arc<make::Pending> {
    let host = test_programs::mesh(Z, Options::default()).expect("translated");
    let mesh = Shader::for_test("mesh", Translated { host, used: Vec::new(), format: false });
    let mut state = host::GraphicsState::default();
    state.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    state.depth_format = DXGI_FORMAT_D32_FLOAT;
    Arc::new(make::Pending::new(vec![mesh], Some(Box::new(state)), &[]))
}

/// The depth [`SIDE`] by [`SIDE`] pixels have after one draw over all of
/// them with `p`, from 1 before it; `mask` is the pixel stage's user data.
fn depth_after(m: &crate::metal::Metal, p: &metal::MetalPipeline, mask: Option<u32>) -> Vec<f32> {
    let side = u64::from(SIDE);
    // Depth32Float; a render target the GPU alone holds.
    let depth = m
        .texture(TextureArgs { kind: 2, format: 252, width: side, height: side, usage: 1 | 4, storage: 2, ..Default::default() })
        .expect("a depth target");
    let texels = m.new_buffer(1 << 16).expect("texels");
    let mut s = Stream::default();
    s.pass(&[], Some((Attachment { texture: depth.handle, load: 1, ..Default::default() }, 1.0)), None, (SIDE, SIDE), 1, 1);
    s.render_pipeline(p.handle, p.depth);
    s.raster(0, 0, 0, [0.0; 3], 0);
    s.viewports(&[[0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0]]);
    s.scissors(&[[0, 0, SIDE, SIDE]]);
    // (size, x, y, tint): a triangle past every edge of the target.
    let user: Vec<u8> = [4.0f32, -1.0, -1.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    s.args(RenderStage::Mesh, (0, 0), &user);
    if let Some(mask) = mask {
        let user: Vec<u8> = [mask, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        s.args(RenderStage::Fragment, (0, 0), &user);
    }
    s.draw_mesh([1, 1, 1], p.threads);
    s.end_pass();
    s.download(depth.handle, 0, 0, [0; 3], [SIDE, SIDE, 1], texels.handle, 0, 256, 256 * side);
    let serial = m.submit(&mut s).unwrap_or_else(|bad| panic!("the stream stopped at word {bad}"));
    assert!(m.wait(serial, Duration::from_secs(20)) >= serial, "the GPU did not finish");
    assert_eq!(m.errors(), 0, "a command buffer ended in an error");
    let at = |x: u32, y: u32| (texels.cpu + (256 * y + 4 * x) as usize) as *const f32;
    // SAFETY: the GPU finished; the rows are the buffer's.
    let read = (0..SIDE * SIDE).map(|i| unsafe { at(i % SIDE, i / SIDE).read() }).collect();
    m.release(depth.handle);
    read
}

#[test]
fn a_depth_only_draw_leaves_depth_where_its_mask_keeps_a_pixel() {
    let name = "a_depth_only_draw_leaves_depth_where_its_mask_keeps_a_pixel";
    let Some(m) = crate::metal::metal().filter(|_| crate::metal::on()) else {
        println!("SKIPPED {name}: no Metal bridge (VICTORY_GPU=metal, VICTORY_METAL_DLL, WINEDLLPATH)");
        return;
    };
    let p = depth_only();
    let wait = |what: &str, there: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !there() {
            assert!(started.elapsed() < Duration::from_secs(30), "{what} was not made");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    make::begin(&p);
    wait("the pipeline", &|| make::state(&p).is_some());
    let whole = make::ready_metal(&p).expect("Metal refused the depth pipeline. Check VICTORY_MSC_LIB and the bridge log");
    assert_eq!(whole.stages.len(), 1, "depth alone");
    assert!(depth_after(m, whole, None).iter().all(|&d| d == Z), "the draw covers the target");
    assert!(p.lod.get().is_none(), "made only when a draw asks");
    // Twice: it is made once.
    make::want_lod(&p);
    make::want_lod(&p);
    wait("the variant", &|| p.lod.get().is_some());
    let (masked, pull) = p.lod.get().unwrap();
    assert!(pull.is_none() || mesh_pull());
    let pixel = &masked.stages[1].0;
    assert!(pixel.is_coverage());
    assert_eq!(pixel.translated().unwrap().host.user_data[0].root, RootType::Other(USER_LOD_MASK));
    // The console's crossfades: 25, 50 and 75 % of each quad, and all of it.
    for mask in [0b0001, 0b0010, 0b0100, 0b1000, 0b1001, 0b0110, 0b1110, 0b0111, 0b1111, 0] {
        let depth = depth_after(m, masked, Some(mask));
        for (i, &d) in depth.iter().enumerate() {
            let (x, y) = (i as u32 % SIDE, i as u32 / SIDE);
            let kept = mask >> (x & 1 | (y & 1) << 1) & 1 == 1;
            assert_eq!(d, if kept { Z } else { 1.0 }, "mask {mask:#06b}, pixel ({x}, {y})");
        }
    }
}

#[test]
fn a_learned_depth_only_pipeline_prepares_before_the_first_masked_draw() {
    let Some(m) = crate::metal::metal().filter(|_| crate::metal::on()) else {
        println!("SKIPPED learned depth-only pipeline: no Metal bridge");
        return;
    };
    let p = depth_only();
    let wait = |there: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !there() {
            assert!(started.elapsed() < Duration::from_secs(30), "depth pipeline was not made");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    make::begin(&p);
    wait(&|| make::state(&p).is_some());
    let base = make::ready_metal(&p).expect("Metal refused the depth pipeline");
    assert_eq!(base.stages.len(), 1);
    make::lod_jobs::consider_with(&p, |key| key == p.key.as_str());
    make::lod_jobs::idle();
    wait(&|| p.lod.get().is_some());
    let (masked, _) = p.lod.get().unwrap();
    assert!(masked.stages[1].0.is_coverage());
    let mask = 0b1001;
    for (i, d) in depth_after(m, masked, Some(mask)).into_iter().enumerate() {
        let (x, y) = (i as u32 % SIDE, i as u32 / SIDE);
        assert_eq!(d, if (x ^ y) & 1 == 0 { Z } else { 1.0 });
    }
    assert!(depth_after(m, base, None).iter().all(|&d| d == Z));
}
