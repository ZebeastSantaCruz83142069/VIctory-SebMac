//! Reads of an array of cubes (`Options::cube_arrays`, `lower::cube_array`): the console names both a plain 2D array
//! and an array of cubes "2D array", and a texel of the second by the face plus 8 times the cube. From the WinMac
//! port's 57c102c6 by Petre (kali113), GPL-3.0-or-later.

use super::lower;
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{gfx10, io, ir, resource, structure};

/// `image_sample_lz`, `image_sample_l` (its first word), and the dimension field of each kind of view.
const SAMPLE_LZ: u32 = 0xF09C_0F00;
const SAMPLE_L: u32 = 0xF090_0F00;
const CUBE: u32 = 3 << 3;
const ARRAY: u32 = 5 << 3;

/// Per lane (32, wave32): the record [s, t, layer, level] at entry 1 of the table at s0, sampled from the texture at
/// entry 0 with the clamped point sampler in s8-s11, and the four channels stored to the raw UAV at entry 2.
fn program(sample: u32) -> Vec<u32> {
    vec![
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF40C_0302,
        0xFA00_0000, // s_load_dwordx8 s[12:19], s[4:5], 0x0
        0xF408_0502,
        0xFA00_0020, // s_load_dwordx4 s[20:23], s[4:5], 0x20
        0xF408_0A02,
        0xFA00_0040, // s_load_dwordx4 s[40:43], s[4:5], 0x40
        0xB008_0092, // s_movk_i32 s8, 0x92 (clamp to the edge)
        0xBE89_03FF,
        0x00FF_F000, // s_mov_b32 s9, 0xfff000 (every level)
        0xBE8A_0380, // s_mov_b32 s10, 0 (point)
        0xBE8B_0380, // s_mov_b32 s11, 0
        0x3420_0084, // v_lshlrev_b32 v16, 4, v0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE038_1000,
        0x8005_0C10, // buffer_load_dwordx4 v[12:15], v16, s[20:23], 0 offen
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        sample,
        0x0043_040C, // v[4:7], v[12:], s[12:19], s[8:11]
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0xE078_1000,
        0x800A_0410, // buffer_store_dwordx4 v[4:7], v16, s[40:43], 0 offen
        0xBF81_0000, // s_endpgm
    ]
}

fn lowered(sample: u32, mac: lower::Mac) -> lower::Lowered {
    let range = |kind, table_offset_dwords, dwords, stride| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride,
        dwords,
        user_data: 0,
        slot: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![
            range(ResourceType::Srv, 0, 8, 0),
            range(ResourceType::Srv, 8, 4, 16),
            range(ResourceType::Uav, 16, 4, 0),
        ],
        io: StageIo::Cs(ComputeIo { rsrc2: 1 << 1, threads: [32, 1, 1] }),
        code: program(sample).iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io::raise");
    lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
        atomic_locks: false,
        atomic_lock_rounds: false,
        atomic_umax: false,
        bias_as_gradients: false,
        host_wave32: false,
        narrow_waves: false,
        halves_local: Default::default(),
        mac,
        view_marks: false,
    })
    .expect("lowers")
}

fn on() -> lower::Mac {
    lower::Mac { cube_arrays: true, ..Default::default() }
}

#[test]
fn the_test_programs_are_what_their_comments_say() {
    let text = |sample: u32| {
        let code: Vec<u8> = program(sample).iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = gfx10::decode(&code).expect("decodes");
        insts.iter().map(|i| i.text(true)).find(|t| t.starts_with("image")).expect("a sample")
    };
    assert_eq!(text(SAMPLE_LZ | ARRAY), "image_sample_lz v[4:7], v[12:14], s[12:19], s[8:11] dmask:0xf dim:SQ_RSRC_IMG_2D_ARRAY");
    assert_eq!(text(SAMPLE_LZ | CUBE), "image_sample_lz v[4:7], v[12:14], s[12:19], s[8:11] dmask:0xf dim:SQ_RSRC_IMG_CUBE");
    assert_eq!(text(SAMPLE_L | ARRAY), "image_sample_l v[4:7], v[12:15], s[12:19], s[8:11] dmask:0xf dim:SQ_RSRC_IMG_2D_ARRAY");
}

/// With the option a 2D array's sample is a cube's (the face coordinates made a direction) and the layer taken apart:
/// one conversion to a whole number, a mask, a shift and two conversions back.
#[test]
fn an_array_sample_becomes_a_cube_arrays() {
    let made = |sample, mac| lowered(sample, mac);
    let array = made(SAMPLE_LZ | ARRAY, on());
    assert_ne!(array.dxil, made(SAMPLE_LZ | ARRAY, Default::default()).dxil);
    let cube = made(SAMPLE_LZ | CUBE, Default::default());
    assert_eq!(array.shape.instructions, cube.shape.instructions + 5);
}

/// Everything else is translated as without the option: a cube, and the other samples of an array.
#[test]
fn other_samples_are_as_they_were() {
    for sample in [SAMPLE_LZ | CUBE, SAMPLE_L | ARRAY] {
        assert_eq!(lowered(sample, on()).dxil, lowered(sample, Default::default()).dxil, "{sample:#x}");
    }
}

/// Lanes read every face of five cubes through a cube array view, one texel each: the cube, the face and the texel are
/// the ones the console names. What the program read before, as a plain 2D array through the same view, is printed: the
/// view is of another type, so what comes back is the host's own affair.
#[cfg(windows)]
#[test]
fn lanes_read_the_cube_their_layer_names() {
    use super::host::{Dispatch, Host, Root, Stride, View};
    use super::{HostShader, validator};
    const CUBES: u32 = 5;
    let texel = |cube: u32, face: u32, x: u32, y: u32| (100 * cube + 10 * face + 2 * y + x + 1) as f32;
    let mut texels = Vec::new();
    for layer in 0..6 * CUBES {
        for at in 0..4 {
            texels.push([texel(layer / 6, layer % 6, at % 2, at / 2), layer as f32, 0.0, 1.0]);
        }
    }
    // Lane: the face, the cube and the texel it reads.
    let read = |lane: u32| (lane % 6, (lane * 7 / 6) % CUBES, lane % 2, lane / 2 % 2);
    let input: Vec<u32> = (0..32)
        .flat_map(|lane| {
            let (face, cube, x, y) = read(lane);
            // A face spans 1 to 2.
            [1.25 + 0.5 * x as f32, 1.25 + 0.5 * y as f32, (face + 8 * cube) as f32, 0.0].map(f32::to_bits)
        })
        .collect();
    let want: Vec<f32> = (0..32)
        .map(|lane| {
            let (face, cube, x, y) = read(lane);
            texel(cube, face, x, y)
        })
        .collect();
    let views = [
        View::CubeArray(2, CUBES, &texels),
        View::Buffer { data: &input, stride: Stride::Structured(16) },
        View::RawUav(32 * 4),
    ];
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        for (form, mac) in [("as a 2D array", Default::default()), ("as an array of cubes", on())] {
            let l = lowered(SAMPLE_LZ | ARRAY, mac);
            let shader = HostShader {
                stage: HwStage::Cs,
                dxil: l.dxil,
                user_data: l.user_data,
                static_samplers: l.samplers.iter().map(|&w| super::StaticSampler::from_words(w)).collect(),
                samplers: l.samplers,
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_srv_bytes: l.root_srv_bytes,
                memory: l.memory,
                memory_writes: l.memory_writes,
                view_addresses: l.view_addresses,
                heap: l.heap,
                heap_writes: l.heap_writes,
                view_marks: l.view_marks,
                host_reads: Default::default(),
            };
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                v.validate(&mut shader.dxil.clone()).expect("DXIL validation failed");
            }
            let (root, pso) = host.compute_pipeline(&shader).unwrap_or_else(|e| panic!("{label}: {e}"));
            let mut user = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                user[u.index as usize] = 0;
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch { roots: vec![(0, Root::Constants(user))], views: &views, samplers: &[], groups: [1, 1, 1] },
                )
                .unwrap_or_else(|e| panic!("{label}: {e}"));
            let red: Vec<f32> = out[0].iter().step_by(4).map(|&x| f32::from_bits(x)).collect();
            let right = red.iter().zip(&want).filter(|(a, b)| a == b).count();
            println!("{label}, {form}: {right} of 32 lanes right, the first are {:?} (want {:?})", &red[..4], &want[..4]);
            if mac.cube_arrays {
                assert_eq!(red, want, "{label}");
            }
        }
    }
}
