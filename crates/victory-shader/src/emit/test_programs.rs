//! Hand-assembled programs for the tests of other crates (feature
//! `test-programs`; in no build of the runtime).

use super::bitcode::{Attr, Bin, Cast, Term, V};
use super::container::{self, SigElement};
use super::shader::Shader;
use super::{HostShader, Options, emit_with};
use crate::dxbc::{Container, FourCC};
use crate::native::{ComputeIo, HwStage, MeshIo, NativeProgram, ResourceType, RootParam, RootType, StageIo, Usage, UsedResource, VsOutput};
use crate::{ShaderError, io, ir, resource, structure};

/// The threads of [`mesh`]'s group, each with a vertex and a primitive.
pub const MESH_THREADS: u32 = 32;

fn element(name: &str, kind: u8, interp: u8, row: u32) -> SigElement {
    SigElement { name: name.into(), index: 0, kind, comp: 9, interp, row: Some(row), col: 0, cols: 4, usage: 0xF, half: false }
}

/// A mesh program of groups of [`MESH_THREADS`] that shows all a thread is
/// given. Its user data are four floats `(size, x, y, tint)`: thread `t` of
/// group `g` writes the vertex `(x + size * (t & 1), y + size * (t & 2), z,
/// 1)` with the attribute `(tint, g, t, size)`, and the primitive `(t, 1, 2)`.
pub fn mesh(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_of(z, false, options)
}

/// [`mesh`] with a product that both the position and the attribute take:
/// the vertex is `(x + size * (t & 1), y + size * t, z, 1)` and the attribute
/// `(tint, size * t, t, size)`, the two `size * t` one multiply. A compute
/// form that writes the attribute keeps that product for it; one that does
/// not has it for the position's add alone, where a compiler that fuses a
/// multiply and an add would round once, not twice.
pub fn mesh_sharing_a_product(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_of(z, true, options)
}

/// [`mesh`] whose attribute the console holds as 16-bit floats, one a dword
/// (its stage data `fp16`, its signature's type 6): each channel is the low
/// half of the dword exported for it, so the first is the low half of the
/// tint's bits and the last of the size's (the high halves are no part of
/// it). For `VICTORY_METAL_PULL_LEAN=f16` (`Options::pull_keep`'s `half`).
pub fn mesh_of_halves(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, true, Primitive::All, options)
}

/// [`mesh`] whose odd threads export no primitive: they branch past the
/// export. For `VICTORY_METAL_PULL_ONCE` (`Options::mesh_pull_once`).
pub fn mesh_branching_past_the_primitive(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::Branch, options)
}

/// The same primitives, but every thread runs up to the export and past it,
/// the odd ones outside EXEC there.
pub fn mesh_guarding_the_primitive(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::Guard, options)
}

/// [`mesh`] with two exports of a primitive, as the title's programs have
/// them: the even threads' (`t`, 1, 2) and, past a branch round that, the
/// odd threads' (`t`, 2, 1).
pub fn mesh_with_a_primitive_on_either_side(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::EitherSide, options)
}

/// [`mesh_branching_past_the_primitive`], but the branch leads to a block that
/// one after the export leads to too: a store past the last export is made on
/// the ways there, not where they meet.
pub fn mesh_branching_far_past_the_primitive(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::FarBranch, options)
}

/// [`mesh`] with a loop of three rounds before the primitive's export, whose
/// last block always goes back (so the loop limit stops a lane there).
pub fn mesh_looping_before_the_primitive(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::AfterLoop, options)
}

/// [`mesh`] that exports its primitive in a loop, three times the same.
pub fn mesh_looping_over_the_primitive(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, false, false, Primitive::InLoop, options)
}

/// [`mesh_with_a_primitive_on_either_side`] in groups of `THREADS`, more than
/// one wave: thread `t` is the group's, and the vertices of wave `t / 32` lie
/// that many times [`WAVE_APART`] to the right. (The primitives of every wave
/// name the first wave's vertices 1 and 2.) For the form that leaves out
/// thread groups whose waves must agree.
pub fn wide_mesh_with_a_primitive_on_either_side<const THREADS: u32>(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_of_threads(z, THREADS, false, false, Primitive::EitherSide, options)
}

/// [`mesh_looping_over_the_primitive`], as
/// [`wide_mesh_with_a_primitive_on_either_side`].
pub fn wide_mesh_looping_over_the_primitive<const THREADS: u32>(z: f32, options: Options) -> Result<HostShader, ShaderError> {
    mesh_of_threads(z, THREADS, false, false, Primitive::InLoop, options)
}

/// The ways round a primitive's export, each in groups of `threads` as
/// [`wide_mesh_with_a_primitive_on_either_side`] has them (32: the programs
/// of [`MESH_THREADS`] themselves), with a name.
#[cfg(test)]
pub(crate) fn meshes_of_all_ways(z: f32, threads: u32, options: Options) -> Vec<(&'static str, Result<HostShader, ShaderError>)> {
    [
        ("all", Primitive::All),
        ("a branch", Primitive::Branch),
        ("a guard", Primitive::Guard),
        ("either side", Primitive::EitherSide),
        ("a far branch", Primitive::FarBranch),
        ("after a loop", Primitive::AfterLoop),
        ("in a loop", Primitive::InLoop),
    ]
    .map(|(name, primitive)| (name, mesh_of_threads(z, threads, false, false, primitive, options)))
    .into()
}

/// How far to the right of the wave before it a wave of a wide mesh lies.
pub const WAVE_APART: f32 = 0.75;

/// What is round the primitive's export of a [`mesh_built`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Primitive {
    /// Nothing: every thread exports.
    All,
    Branch,
    Guard,
    EitherSide,
    FarBranch,
    AfterLoop,
    InLoop,
}

fn mesh_of(z: f32, shared: bool, options: Options) -> Result<HostShader, ShaderError> {
    mesh_built(z, shared, false, Primitive::All, options)
}

fn mesh_built(z: f32, shared: bool, halves: bool, primitive: Primitive, options: Options) -> Result<HostShader, ShaderError> {
    mesh_of_threads(z, MESH_THREADS, shared, halves, primitive, options)
}

fn mesh_of_threads(z: f32, threads: u32, shared: bool, halves: bool, primitive: Primitive, options: Options) -> Result<HostShader, ShaderError> {
    assert!(threads.is_power_of_two() && (32..=128).contains(&threads));
    // The vertex's y: `s10 + s8 * v3`, or `s10 + v14` with `v14 = s8 * t`.
    let y: &[u32] = if shared {
        &[
            0x7E16_0D01, // v_cvt_f32_u32 v11, v1
            0x101C_1608, // v_mul_f32 v14, s8, v11
            0x0610_1C0A, // v_add_f32 v8, s10, v14
        ]
    } else {
        &[
            0x1010_0608, // v_mul_f32 v8, s8, v3
            0x0610_100A, // v_add_f32 v8, s10, v8
        ]
    };
    // The thread: its lane, and in a wide mesh 32 for each wave before its.
    let thread: &[u32] = if threads == 32 {
        &[
            0xD765_0001, // v_mbcnt_lo_u32_b32 v1, -1, 0
            0x0001_00C1,
        ]
    } else {
        &[
            0x900D_9303, // s_lshr_b32 s13, s3, 19: the wave's number (bits 24-27) times 32
            0xD765_0001, // v_mbcnt_lo_u32_b32 v1, -1, s13
            0x0000_1AC1,
        ]
    };
    let step = (WAVE_APART / 32.0).to_bits();
    let apart: &[u32] = if threads == 32 {
        &[]
    } else {
        &[
            0x7E1E_0C0D, // v_cvt_f32_u32 v15, s13
            0x101E_1EFF, // v_mul_f32 v15, step, v15
            step,
            0x0608_090F, // v_add_f32 v4, v15, v4
        ]
    };
    let head = [
        0x7E04_0505u32, // v_readfirstlane_b32 s2, v5: the group times the stride
        0x9002_8002 | threads.trailing_zeros() << 8, // s_lshr_b32 s2, s2, 5 (6, 7)
        0x3604_0281, // v_and_b32 v2, 1, v1
        0x3606_0282, // v_and_b32 v3, 2, v1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x7E06_0D03, // v_cvt_f32_u32 v3, v3
        0x1008_0408, // v_mul_f32 v4, s8, v2
        0x0608_0809, // v_add_f32 v4, s9, v4
    ];
    let tail = [
        0x7E0C_02FFu32, // v_mov_b32 v6, z
        z.to_bits(),
        0x7E0E_02F2, // v_mov_b32 v7, 1.0
        0x7E14_0C02, // v_cvt_f32_u32 v10, s2
        0x7E16_0D01, // v_cvt_f32_u32 v11, v1
        0x7E18_020B, // v_mov_b32 v12, s11
        0x7E1A_0208, // v_mov_b32 v13, s8
        0x3812_02FF, // v_or_b32 v9, 1 << 10 | 2 << 20, v1
        0x0020_0400,
        0xF800_020F, // exp param0 v12, v10 (the group) or v14 (the product), v11, v13
        if shared { 0x0D0B_0E0C } else { 0x0D0B_0A0C },
    ];
    // exp prim v9, off, off, off done
    const PRIM: [u32; 2] = [0xF800_0941, 0x0000_0009];
    let prim: &[u32] = match primitive {
        Primitive::All => &PRIM,
        Primitive::Branch => &[
            0x361E_0281, // v_and_b32 v15, 1, v1
            0x7D84_1E80, // v_cmp_eq_u32 vcc_lo, 0, v15
            0xBE8C_3C6A, // s_and_saveexec_b32 s12, vcc_lo
            0xBF88_0002, // s_cbranch_execz past the export
            PRIM[0],
            PRIM[1],
            0xBEFE_030C, // s_mov_b32 exec_lo, s12
        ],
        Primitive::Guard => &[
            0x361E_0281, // the same without the branch
            0x7D84_1E80,
            0xBE8C_3C6A,
            PRIM[0],
            PRIM[1],
            0xBEFE_030C,
        ],
        Primitive::EitherSide => &[
            0x361E_0281, // as with a branch
            0x7D84_1E80,
            0xBE8C_3C6A,
            0xBF88_0002,
            PRIM[0],
            PRIM[1],
            0x8A7E_7E0C, // s_andn2_b32 exec_lo, s12, exec_lo
            0xBF88_0004, // s_cbranch_execz past the other
            0x381E_02FF, // v_or_b32 v15, 2 << 10 | 1 << 20, v1
            0x0010_0800,
            0xF800_0941, // exp prim v15, off, off, off done
            0x0000_000F,
            0xBEFE_030C, // s_mov_b32 exec_lo, s12
        ],
        Primitive::FarBranch => &[
            0x361E_0281, // as with a branch
            0x7D84_1E80,
            0xBE8C_3C6A,
            0xBF88_0004, // s_cbranch_execz far past the export
            PRIM[0],
            PRIM[1],
            0xBF88_0001, // s_cbranch_execz to the same place
            0x7E1E_0280, // v_mov_b32 v15, 0
            0xBEFE_030C, // s_mov_b32 exec_lo, s12
        ],
        Primitive::AfterLoop => &[
            0xBE8C_0383, // s_mov_b32 s12, 3
            0xBF07_800C, // loop: s_cmp_lg_u32 s12, 0
            0xBF84_0002, // s_cbranch_scc0 out
            0x800C_C10C, // s_add_u32 s12, s12, -1
            0xBF82_FFFC, // s_branch loop
            PRIM[0],     // out:
            PRIM[1],
        ],
        Primitive::InLoop => &[
            0xBE8C_0383, // s_mov_b32 s12, 3
            PRIM[0],     // loop:
            PRIM[1],
            0x800C_C10C, // s_add_u32 s12, s12, -1
            0xBF07_800C, // s_cmp_lg_u32 s12, 0
            0xBF85_FFFB, // s_cbranch_scc1 loop
        ],
    };
    let end = [
        0xF800_08CFu32, // exp pos0 v4, v8, v6, v7 done
        0x0706_0804,
        0xBF81_0000, // s_endpgm
    ];
    let words: Vec<u32> = thread.iter().chain(&head).chain(apart).chain(y).chain(&tail).chain(prim).chain(&end).copied().collect();
    let native = NativeProgram {
        stage: HwStage::Ms,
        wave64: false,
        vgprs: 16,
        layout: vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 }],
        used: vec![],
        io: StageIo::Ms(MeshIo {
            outputs: vec![VsOutput { usage: Usage::Generic, row: 1, param: 0, fp16: halves, pack2: false }],
            clip_cntl: 0,
            threads,
            max_vertices: threads,
            max_primitives: threads,
            topology: 2,
            lds_bytes: 0,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let mut osg1 = container::signature(&[element("SV_Position", 3, 0, 0), element("TEXCOORD", 0, 0, 1)], false);
    if halves {
        // The attribute's row (the second, by register) a 16-bit float, as the console writes it.
        osg1[8 + 32 + 16..8 + 32 + 20].copy_from_slice(&6u32.to_le_bytes());
    }
    let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
    let c = Container::parse(&bytes)?;
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    emit_with(&c, &native, &p, &st, &io, &res, options)
}

/// The threads of [`read_and_store`]'s group.
pub const STORE_THREADS: u32 = 32;

/// A compute program of one group of [`STORE_THREADS`]. Its user data are the
/// table of a typed unordered buffer view, the table of a raw buffer view, a
/// byte `at` and an element `to`: thread `t` reads the dword at byte `at + 4
/// t` of the second and stores it, four times, as element `to + t` of the
/// first.
pub fn read_and_store(options: Options) -> Result<HostShader, ShaderError> {
    read_make_and_store(
        &[
            0x7E06_0302, // v_mov_b32 v3, v2
            0x7E08_0302, // v_mov_b32 v4, v2
            0x7E0A_0302, // v_mov_b32 v5, v2
        ],
        options,
    )
}

/// [`read_and_store`] of the dword read, its reciprocal as `v_rcp_f32` and as
/// `v_rcp_iflag_f32` give it, and what `chain` steps of `x = 1 / (0.5 + x)`
/// make of it.
pub fn reciprocals(chain: usize, options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![
        0x7E06_5502u32, // v_rcp_f32 v3, v2
        0x7E08_5702,    // v_rcp_iflag_f32 v4, v2
        0x7E0A_0302,    // v_mov_b32 v5, v2
    ];
    for _ in 0..chain {
        words.push(0x060A_0AF0); // v_add_f32 v5, 0.5, v5
        words.push(0x7E0A_5505); // v_rcp_f32 v5, v5
    }
    read_make_and_store(&words, options)
}

/// What [`medians`] stores of the dword read, `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medians {
    /// The medians of `x`, 0 and 65504, in three orders, and in the other three.
    Between,
    BetweenTurned,
    /// Those of `x`, the thread's number and 40, in three orders.
    Unknown,
    /// 1 over the greater of +0 and `x`, 1 over the lesser, and `x`.
    Zeros,
}

/// [`read_and_store`] of the dword read and three values of `which`; the
/// medians are read by a sum with 0 alone.
pub fn medians(which: Medians, options: Options) -> Result<HostShader, ShaderError> {
    const X: u32 = 0x102; // v2
    const N: u32 = 0x107; // v7
    const LITERAL: u32 = 255;
    let median = |to: u32, [a, b, c]: [u32; 3], literal: f32| {
        // v_med3_f32 v<to>, a, b, c; v_add_f32 v<to>, 0, v<to>.
        [0xD557_0000 | to, a | b << 9 | c << 18, literal.to_bits(), 0x0600_0080 | to << 17 | to << 9]
    };
    let three = |orders: [[u32; 3]; 3], literal| -> Vec<u32> { (3..).zip(orders).flat_map(|(to, order)| median(to, order, literal)).collect() };
    let words = match which {
        Medians::Between => three([[X, 128, LITERAL], [128, X, LITERAL], [128, LITERAL, X]], 65504.0),
        Medians::BetweenTurned => three([[LITERAL, 128, X], [LITERAL, X, 128], [X, LITERAL, 128]], 65504.0),
        Medians::Unknown => {
            let mut words = vec![0x7E0E_0D00]; // v_cvt_f32_u32 v7, v0
            words.extend(three([[X, N, LITERAL], [LITERAL, N, X], [N, X, LITERAL]], 40.0));
            words
        }
        Medians::Zeros => vec![
            0x2006_0480, // v_max_f32 v3, 0, v2
            0x7E06_5503, // v_rcp_f32 v3, v3
            0x1E08_0480, // v_min_f32 v4, 0, v2
            0x7E08_5504, // v_rcp_f32 v4, v4
            0x7E0A_0302, // v_mov_b32 v5, v2
        ],
    };
    read_make_and_store(&words, options)
}

/// [`read_and_store`] of what a loop makes of constants of the raw view:
/// five times over 24 of its dwords read by `s_buffer_load_dword` (the first
/// 15 in turn) are folded into a float that begins as the thread's number; so
/// is, at address `[60] + 4`, one whose address is read from it; and, in the
/// fourth pass alone, the one at byte 256, past a view of 64. Its every
/// field is that float.
pub fn loop_constants(options: Options) -> Result<HostShader, ShaderError> {
    loop_constants_and(&[], options)
}

/// [`loop_constants`] with, in a branch no pass takes, reads through the raw
/// view after that one in its table.
pub fn loop_constants_and_a_stale_view(options: Options) -> Result<HostShader, ShaderError> {
    let stale = [
        0xBF06_BF14u32, // s_cmp_eq_u32 s20, 63
        0xBF84_0009,    // s_cbranch_scc0 over the nine words
        0xF408_0706,
        0xFA00_0010, // s_load_dwordx4 s[28:31], s[12:13], 0x10
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF420_058E,
        0xFA00_0010, // s_buffer_load_dword s22, s[28:31], 16
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x1004_04F0, // v_mul_f32 v2, 0.5, v2
        0x0604_0416, // v_add_f32 v2, s22, v2
        0xBF80_0000, // s_nop 0
    ];
    loop_constants_and(&stale, options)
}

fn loop_constants_and(more: &[u32], options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![
        0x7E04_0D00u32, // v_cvt_f32_u32 v2, v0
        0xBE94_0380,    // s_mov_b32 s20, 0
    ];
    let head = words.len();
    for k in 0..24u32 {
        words.extend([
            0xF420_0548,
            0xFA00_0000 | 4 * (k % 15), // s_buffer_load_dword s21, s[16:19], 4 k
            0xBF8C_C07F,                // s_waitcnt lgkmcnt(0)
            0x1004_04F0,                // v_mul_f32 v2, 0.5, v2
            0x0604_0415,                // v_add_f32 v2, s21, v2
        ]);
    }
    words.extend([
        0xF420_0608,
        0xFA00_003C, // s_buffer_load_dword s24, s[16:19], 60
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF420_05C8,
        0x3000_0004, // s_buffer_load_dword s23, s[16:19], s24 + 4
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x0604_0417, // v_add_f32 v2, s23, v2
        0xBF06_8314, // s_cmp_eq_u32 s20, 3
        0xBF84_0005, // s_cbranch_scc0 over the five words
        0xF420_0588,
        0xFA00_0100, // s_buffer_load_dword s22, s[16:19], 256
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x1004_04F0, // v_mul_f32 v2, 0.5, v2
        0x0604_0416, // v_add_f32 v2, s22, v2
    ]);
    words.extend(more);
    words.extend([
        0x8014_8114u32, // s_add_u32 s20, s20, 1
        0xBF0A_8514,    // s_cmp_lt_u32 s20, 5
    ]);
    let back = head as i32 - (words.len() as i32 + 1);
    words.extend([
        0xBF85_0000 | u32::from(back as i16 as u16), // s_cbranch_scc1 the loop
        0x7E06_0302,                                 // v_mov_b32 v3, v2
        0x7E08_0302,                                 // v_mov_b32 v4, v2
        0x7E0A_0302,                                 // v_mov_b32 v5, v2
    ]);
    read_make_and_store(&words, options)
}

/// What [`narrow_writes`] writes of the dword read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Narrow {
    /// Adds it to the dword there, and stores what was there as dword `t`.
    Add,
    /// Its lowest byte, or its low half.
    Byte,
    Half,
}

/// [`read_and_store`] through a raw first view, into which thread `t` writes
/// at byte `to + 4 t`, as `which` says.
pub fn narrow_writes(which: Narrow, options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![
        0x340E_0082u32, // v_lshlrev_b32 v7, 2, v0
        0x4A0C_0E03,    // v_add_nc_u32 v6, s3, v7
    ];
    words.extend(match which {
        Narrow::Add => &[
            0xE0C8_5000u32,
            0x8002_0206, // buffer_atomic_add v2, v6, s[8:11], 0 offen glc
            0xBF8C_3F70, // s_waitcnt vmcnt(0)
            0xE070_1000,
            0x8002_0207, // buffer_store_dword v2, v7, s[8:11], 0 offen
        ][..],
        Narrow::Byte => &[0xE060_1000, 0x8002_0206], // buffer_store_byte v2, v6, s[8:11], 0 offen
        Narrow::Half => &[0xE068_1000, 0x8002_0206], // buffer_store_short v2, v6, s[8:11], 0 offen
    });
    read_and(&words, options)
}

/// [`read_and_store`] with `make` between the two: v2 is the dword read, v2
/// to v5 are stored.
fn read_make_and_store(make: &[u32], options: Options) -> Result<HostShader, ShaderError> {
    let mut words = make.to_vec();
    words.extend([
        0xE01C_2000u32,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
    ]);
    read_and(&words, options)
}

/// The numbers [`number_chain`] asks for in turn, and what it stores for each.
pub const CHAIN: [(u32, u32); 12] =
    [(1, 1), (2, 4), (3, 2), (4, 64), (5, 16), (28, 262_144), (29, 8224), (13, 5), (14, 32769), (6, 128), (31, 98305), (8, 4096)];
/// What [`number_chain`] stores for any other number.
pub const CHAIN_ELSE: u32 = 33280;

/// [`read_and_store`] of what a chain of comparisons with constants
/// ([`CHAIN`]) gives for the first thread's dword, as a float, and three
/// zeros (`Options::number_chains`).
pub fn number_chain(options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![0x7E38_0502u32]; // v_readfirstlane_b32 s28, v2
    for (left, (x, gives)) in (0..CHAIN.len() as u32).rev().zip(CHAIN) {
        words.extend([
            0xBF06_801C | x << 8, // s_cmp_eq_u32 s28, x
            0xBF84_0003,          // s_cbranch_scc0 to the next one
            0xBE9D_03FF,
            gives,                      // s_mov_b32 s29, what it gives
            0xBF82_0000 | (left * 5 + 2), // s_branch past the last
        ]);
    }
    words.extend([
        0xBE9D_03FF,
        CHAIN_ELSE,  // s_mov_b32 s29, CHAIN_ELSE
        0x7E04_0C1D, // v_cvt_f32_u32 v2, s29
        0x7E06_0280, // v_mov_b32 v3, 0
        0x7E08_0280, // v_mov_b32 v4, 0
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xE01C_2000,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
    ]);
    read_and_with(&words, 8, options)
}

/// The masks of `v_cmp_class` that `Options::class_bits` knows: an infinity,
/// a NaN, either, neither, a zero. A number of five bits of [`classes`] and
/// [`class_sweep`] has the first one's answer highest.
pub const CLASS_MASKS: [u32; 5] = [0x204, 0x003, 0x207, 0x1F8, 0x060];

const V_CMP_CLASS_F32: u32 = 0x88;
const V_CMP_CLASS_F16: u32 = 0x8F;

/// `v_cmp_class` (`op`, VOP3) of v`src` and mask operand `mask` into vcc_lo,
/// with `abs`, `neg` and the high half (`high`, of a 16-bit one).
fn class_of(op: u32, src: u32, mask: u32, [abs, neg, high]: [bool; 3]) -> [u32; 2] {
    [0xD400_006A | op << 16 | u32::from(abs) << 8 | u32::from(high) << 11, 0x100 | src | mask << 9 | u32::from(neg) << 29]
}

/// `v_add_co_ci_u32 v<to>, vcc_lo, v<to>, v<to>, vcc_lo`: twice it and the bit.
const fn append_vcc(to: u32) -> u32 {
    0x5000_0100 | to << 17 | to << 9 | to
}

/// [`read_and_store`] of the dword read, `x`, and of the classes of what is
/// made of it: numbers of five bits a value ([`CLASS_MASKS`], constants all),
/// as many in a float, the first highest. In turn: those of `x` by
/// `v_cmpx_class_f32`; of `1 / x`, `x * (1 / x)`, `x * x` and `sqrt(x)`; of
/// `x`, `|x|`, `-x` and `-|x|`; of `fma(x, x, 1 / x)`, `x * x + 1 / x`, `x` as
/// an f16 and, from a high half, that negated.
pub fn classes(options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![
        0x7E10_5502u32, // v_rcp_f32 v8, v2
        0x1012_1102,    // v_mul_f32 v9, v2, v8
        0x1014_0502,    // v_mul_f32 v10, v2, v2
        0x7E16_6702,    // v_sqrt_f32 v11, v2
        0xD54B_000C,
        0x0422_0502, // v_fma_f32 v12, v2, v2, v8
        0x061A_110A, // v_add_f32 v13, v10, v8
        0x7E1C_1502, // v_cvt_f16_f32 v14, v2
        0x341E_1C90, // v_lshlrev_b32 v15, 16, v14
        0x7E20_0280, // v_mov_b32 v16, 0
        0x7E22_0280, // v_mov_b32 v17, 0
        0x7E24_0280, // v_mov_b32 v18, 0
        0x7E26_0280, // v_mov_b32 v19, 0
    ];
    let plain = [false; 3];
    for (to, op, src, how) in [
        (16, V_CMP_CLASS_F32, 8, plain),
        (16, V_CMP_CLASS_F32, 9, plain),
        (16, V_CMP_CLASS_F32, 10, plain),
        (16, V_CMP_CLASS_F32, 11, plain),
        (17, V_CMP_CLASS_F32, 2, plain),
        (17, V_CMP_CLASS_F32, 2, [true, false, false]),
        (17, V_CMP_CLASS_F32, 2, [false, true, false]),
        (17, V_CMP_CLASS_F32, 2, [true, true, false]),
        (18, V_CMP_CLASS_F32, 12, plain),
        (18, V_CMP_CLASS_F32, 13, plain),
        (18, V_CMP_CLASS_F16, 14, plain),
        (18, V_CMP_CLASS_F16, 15, [false, true, true]),
    ] {
        for mask in CLASS_MASKS {
            // (255: the literal that follows.)
            words.extend(class_of(op, src, 255, how));
            words.extend([mask, append_vcc(to)]);
        }
    }
    for (k, mask) in (0u32..).zip(CLASS_MASKS) {
        words.extend([
            0x7E28_02FF,
            mask,                               // v_mov_b32 v20, mask
            0xBE9C_037E,                        // s_mov_b32 s28, exec_lo
            0x7D30_2902,                        // v_cmpx_class_f32 v2, v20
            0x3826_2600 | (128 + (0x10 >> k)),  // v_or_b32 v19, 16 >> k, v19
            0xBEFE_031C,                        // s_mov_b32 exec_lo, s28
        ]);
    }
    words.extend([
        0x7E04_0D13, // v_cvt_f32_u32 v2, v19
        0x7E06_0D10, // v_cvt_f32_u32 v3, v16
        0x7E08_0D11, // v_cvt_f32_u32 v4, v17
        0x7E0A_0D12, // v_cvt_f32_u32 v5, v18
        0xE01C_2000,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
    ]);
    read_and_with(&words, 21, options)
}

/// How many numbers a thread of [`class_sweep`] looks at (`half`: f16s).
pub const fn class_sweep_length(half: bool) -> u32 {
    if half { 1 << 12 } else { 1 << 20 }
}

/// Every number of a run of [`class_sweep_length`]`(half)` a thread, thread
/// `t`'s from the raw view's first dword plus `t` of its lengths on, by its
/// bits (`half`: the low 16, as an f16): asked of [`CLASS_MASKS`] as constants
/// and of the same five masks read from the view's second to sixth dword,
/// which a translator can not know. What it stores: how many answered the two
/// differently, and, of the constants' answers, how many were an infinity or
/// a zero, a NaN, and neither infinity nor NaN.
pub fn class_sweep(half: bool, options: Options) -> Result<HostShader, ShaderError> {
    // What the thread counts: v9 differ, v10 infinity or zero, v11 NaN, v12 neither.
    let mut words = vec![
        0x7E1A_0280u32, // v_mov_b32 v13, 0
        0x7E1C_0280,    // v_mov_b32 v14, 0
    ];
    let op = if half { V_CMP_CLASS_F16 } else { V_CMP_CLASS_F32 };
    for (sgpr, mask) in (21u32..).zip(CLASS_MASKS) {
        words.extend(class_of(op, 8, 255, [false; 3]));
        words.extend([mask, append_vcc(13)]);
        words.extend(class_of(op, 8, sgpr, [false; 3]));
        words.push(append_vcc(14));
    }
    // v_cmp_ne_u32 vcc_lo, v13, v14; v_add_co_ci_u32 v9, vcc_lo, 0, v9, vcc_lo
    words.extend([0x7D8A_1D0D, 0x5012_1280]);
    for (to, bits) in [(10u32, 0x11u32), (11, 0x08), (12, 0x02)] {
        words.extend([
            0x361E_1A80 | bits,                     // v_and_b32 v15, bits, v13
            0x7D8A_1E80,                            // v_cmp_ne_u32 vcc_lo, 0, v15
            0x5000_0080 | to << 17 | to << 9,       // v_add_co_ci_u32 v<to>, vcc_lo, 0, v<to>, vcc_lo
        ]);
    }
    swept(&words, class_sweep_length(half), options)
}

/// What a thread makes of `length` numbers in a row (4,096 times a power of
/// two): `each` for every one, in v8, thread `t`'s from the raw view's first
/// dword plus `t * length` on. v9 to v12 begin as 0 and are stored in the
/// end, as floats; s21 to s25 are the view's next dwords, v13 to v15 free.
fn swept(each: &[u32], length: u32, options: Options) -> Result<HostShader, ShaderError> {
    // s_buffer_load_dword s<20 + k>, s[16:19], 4 k
    let mut words: Vec<u32> = (0..6u32).flat_map(|k| [0xF420_0008 | (20 + k) << 6, 0xFA00_0000 | 4 * k]).collect();
    words.extend([
        0xBF8C_C07Fu32,                         // s_waitcnt lgkmcnt(0)
        0x3410_0080 | length.trailing_zeros(),  // v_lshlrev_b32 v8, log2(length), v0
        0x4A10_1014,                            // v_add_nc_u32 v8, s20, v8
        0x7E12_0280,                            // v_mov_b32 v9, 0
        0x7E14_0280,                            // v_mov_b32 v10, 0
        0x7E16_0280,                            // v_mov_b32 v11, 0
        0x7E18_0280,                            // v_mov_b32 v12, 0
        0xBE9B_0380,                            // s_mov_b32 s27, 0
    ]);
    let outer = words.len();
    words.push(0xBE9A_0380); // s_mov_b32 s26, 0
    let inner = words.len();
    words.extend(each);
    words.extend([
        0x4A10_1081, // v_add_nc_u32 v8, 1, v8
        0x801A_811A, // s_add_u32 s26, s26, 1
        0xBF0A_FF1A,
        1 << 12, // s_cmp_lt_u32 s26, 4096
    ]);
    // s_cbranch_scc1 back to word `to`.
    let back = |words: &mut Vec<u32>, to: usize| {
        let by = to as i32 - (words.len() as i32 + 1);
        words.push(0xBF85_0000 | u32::from(by as i16 as u16));
    };
    back(&mut words, inner);
    words.extend([
        0x801B_811Bu32, // s_add_u32 s27, s27, 1
        0xBF0A_FF1B,
        length >> 12, // s_cmp_lt_u32 s27, the rounds
    ]);
    back(&mut words, outer);
    words.extend([
        0x7E04_0D09u32, // v_cvt_f32_u32 v2, v9
        0x7E06_0D0A,    // v_cvt_f32_u32 v3, v10
        0x7E08_0D0B,    // v_cvt_f32_u32 v4, v11
        0x7E0A_0D0C,    // v_cvt_f32_u32 v5, v12
        0xE01C_2000,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
    ]);
    read_and_with(&words, 16, options)
}

/// How many numbers a thread of [`halves_sweep`] narrows.
pub const HALVES_SWEEP_LENGTH: u32 = 1 << 20;

/// `s_round_mode`: 16-bit results toward zero.
const ROUND_TOWARD_ZERO: u32 = 0xBFA4_000C;

/// Every f32 of a run of [`HALVES_SWEEP_LENGTH`] a thread, by its bits, made
/// an f16 by `v_cvt_f16_f32` (`toward_zero`: in that round mode), and all of
/// them folded by [`fold_halves`]: the low and the high 16 bits of the fold
/// are the second and the third float stored.
pub fn halves_sweep(toward_zero: bool, options: Options) -> Result<HostShader, ShaderError> {
    let mut words = if toward_zero { vec![ROUND_TOWARD_ZERO] } else { Vec::new() };
    words.extend([
        0x7E1A_0280u32, // v_mov_b32 v13, 0
        0x7E1A_1508,    // v_cvt_f16_f32 v13, v8
        0x7E1C_02FF,
        0x7E00, // v_mov_b32 v14, 0x7E00
    ]);
    words.extend(class_of(V_CMP_CLASS_F16, 13, 255, [false; 3]));
    words.extend([
        0x003,       // (a NaN)
        0x021A_1D0D, // v_cndmask_b32 v13, v13, v14, vcc_lo
        0xD746_000F,
        0x0425_0B09, // v_lshl_add_u32 v15, v9, 5, v9
        0x4A12_1F0D, // v_add_nc_u32 v9, v13, v15
        0x3614_12FF,
        0xFFFF,      // v_and_b32 v10, 0xFFFF, v9
        0x2C16_1290, // v_lshrrev_b32 v11, 16, v9
    ]);
    swept(&words, HALVES_SWEEP_LENGTH, options)
}

/// The fold of [`halves_sweep`] over the f32s of bits `xs`, whose f16s are
/// `half`'s: its 32 bits.
pub fn fold_halves(xs: impl Iterator<Item = u32>, half: impl Fn(u32) -> u32) -> u32 {
    xs.fold(0, |fold: u32, x| fold.wrapping_mul(33).wrapping_add(half(x)))
}

/// [`half_of`] to nearest even, but no finite number an infinity: 65,504 of
/// its sign (without `Options::f16_unbounded`).
pub fn limited_half_of(x: u32) -> u32 {
    let half = half_of(x, false);
    half - u32::from(half & 0x7FFF == 0x7C00 && x & 0x7FFF_FFFF != 0x7F80_0000)
}

/// The f16 of the f32 of bits `x`, rounded to nearest even or toward zero, as
/// IEEE 754 has it; an f32 denormal is a zero, a NaN 0x7E00.
pub fn half_of(x: u32, toward_zero: bool) -> u32 {
    let (sign, size) = (x >> 16 & 0x8000, x & 0x7FFF_FFFF);
    match size {
        0x7F80_0001.. => return 0x7E00,
        0x7F80_0000 => return sign | 0x7C00,
        0..=0x007F_FFFF => return sign,
        _ => {}
    }
    // Units of the f16's last place: 13 bits of the f32's 24 go, and one more
    // for each power of two below 2^-14.
    let power = (size >> 23) as i32 - 127;
    let normal = power >= -14;
    let gone = if normal { 13 } else { (-1 - power).min(25) as u32 };
    let digits = size & 0x007F_FFFF | 0x0080_0000;
    let (kept, rest, half) = (digits >> gone, digits & ((1 << gone) - 1), 1 << (gone - 1));
    let up = !toward_zero && (rest > half || rest == half && kept & 1 == 1);
    let units = kept + u32::from(up) + if normal { ((power + 14) as u32) << 10 } else { 0 };
    sign | units.min(if toward_zero { 0x7BFF } else { 0x7C00 })
}

/// [`read_and_store`] of the dword read, `x`, and as numbers the bits of the
/// f16s of `x`, of `x * x` and, by `v_mul_f16`, of the product of the first
/// with itself (`toward_zero`: in that round mode).
pub fn halves(toward_zero: bool, options: Options) -> Result<HostShader, ShaderError> {
    let mut words = if toward_zero { vec![ROUND_TOWARD_ZERO] } else { Vec::new() };
    words.extend([
        0x7E06_0280u32, // v_mov_b32 v3, 0
        0x7E08_0280,    // v_mov_b32 v4, 0
        0x7E0A_0280,    // v_mov_b32 v5, 0
        0x100E_0502,    // v_mul_f32 v7, v2, v2
        0x7E06_1502,    // v_cvt_f16_f32 v3, v2
        0x7E08_1507,    // v_cvt_f16_f32 v4, v7
        0x6A0A_0703,    // v_mul_f16 v5, v3, v3
        0x7E06_0D03,    // v_cvt_f32_u32 v3, v3
        0x7E08_0D04,    // v_cvt_f32_u32 v4, v4
        0x7E0A_0D05,    // v_cvt_f32_u32 v5, v5
    ]);
    read_make_and_store(&words, options)
}

/// What [`read_and_store`] reads, then `rest`.
fn read_and(rest: &[u32], options: Options) -> Result<HostShader, ShaderError> {
    read_and_with(rest, 8, options)
}

/// [`read_and`] of a program of `vgprs` vector registers.
fn read_and_with(rest: &[u32], vgprs: u16, options: Options) -> Result<HostShader, ShaderError> {
    let mut words = vec![
        0xBE86_0300u32, // s_mov_b32 s6, s0
        0xBE87_0380,    // s_mov_b32 s7, 0
        0xF408_0203,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[6:7], 0x0
        0xBE8C_0301, // s_mov_b32 s12, s1
        0xBE8D_0380, // s_mov_b32 s13, 0
        0xF408_0406,
        0xFA00_0000, // s_load_dwordx4 s[16:19], s[12:13], 0x0
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x4A02_0202, // v_add_nc_u32 v1, s2, v1
        0x4A0C_0003, // v_add_nc_u32 v6, s3, v0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE030_1000,
        0x8004_0201, // buffer_load_dword v2, v1, s[16:19], 0 offen
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
    ];
    words.extend(rest);
    words.push(0xBF81_0000); // s_endpgm
    over_two_views(&words, ResourceType::Srv, vgprs, options)
}

/// A program of [`read_and_store`]'s user data whose raw view is an unordered
/// one: thread `t` adds 1 to the dword at byte `at + 4 t` of it, stores the
/// half 7 at byte `at + 4 t + 2` and the byte 9 at byte `at + 4 t + 1`, and
/// stores what the dword held before, as a float and four times, as element
/// `to + t` of the typed view.
pub fn count_and_store_parts(options: Options) -> Result<HostShader, ShaderError> {
    let words = [
        0xBE86_0300u32, // s_mov_b32 s6, s0
        0xBE87_0380,    // s_mov_b32 s7, 0
        0xF408_0203,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[6:7], 0x0
        0xBE8C_0301, // s_mov_b32 s12, s1
        0xBE8D_0380, // s_mov_b32 s13, 0
        0xF408_0406,
        0xFA00_0000, // s_load_dwordx4 s[16:19], s[12:13], 0x0
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x4A02_0202, // v_add_nc_u32 v1, s2, v1
        0x4A0C_0003, // v_add_nc_u32 v6, s3, v0
        0x7E04_0281, // v_mov_b32 v2, 1
        0x7E0E_0287, // v_mov_b32 v7, 7
        0x7E10_0289, // v_mov_b32 v8, 9
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xE0C8_5000,
        0x8004_0201, // buffer_atomic_add v2, v1, s[16:19], 0 offen glc
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0xE068_1002,
        0x8004_0701, // buffer_store_short v7, v1, s[16:19], 0 offen offset:2
        0xE060_1001,
        0x8004_0801, // buffer_store_byte v8, v1, s[16:19], 0 offen offset:1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x7E06_0302, // v_mov_b32 v3, v2
        0x7E08_0302, // v_mov_b32 v4, v2
        0x7E0A_0302, // v_mov_b32 v5, v2
        0xE01C_2000,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
        0xBF81_0000, // s_endpgm
    ];
    over_two_views(&words, ResourceType::Uav, 16, options)
}

/// The compute program of `words`, one group of [`STORE_THREADS`], whose user
/// data are the table of a typed unordered buffer view, the table of a raw
/// buffer view of kind `raw`, and two dwords.
fn over_two_views(words: &[u32], raw: ResourceType, vgprs: u16, options: Options) -> Result<HostShader, ShaderError> {
    let param = |slot: u8, root| RootParam { root, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: slot, slot };
    let view = |slot: u8, kind| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: slot,
        slot,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs,
        layout: vec![param(0, RootType::Table), param(1, RootType::Table), param(2, RootType::Constants), param(3, RootType::Constants)],
        used: vec![view(0, ResourceType::Uav), view(1, raw)],
        io: StageIo::Cs(ComputeIo { rsrc2: 4 << 1, threads: [STORE_THREADS, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let bytes = crate::dxbc::build(&[]);
    let c = Container::parse(&bytes)?;
    let p = ir::build(&native.code, native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    emit_with(&c, &native, &p, &st, &io, &res, options)
}

/// Threads of [`set_volume_bits`] in each dimension.
pub const VOLUME_THREADS: u32 = 8;

/// A compute program of one group of [`VOLUME_THREADS`] cubed: thread (x, y, z)
/// sets bit (x + y + z) mod 32 of texel (x, y, z) of a volume
/// (`image_atomic_or`). Its user data is the table of an unordered 3D view.
pub fn set_volume_bits(options: Options) -> Result<HostShader, ShaderError> {
    // One user SGPR; the thread's place in the group in v0 to v2.
    on_a_picture(options, 1 << 1 | 2 << 11, [VOLUME_THREADS; 3], &[
        0xBE86_0300, // s_mov_b32 s6, s0
        0xBE87_0380, // s_mov_b32 s7, 0
        0xF40C_0203,
        0xFA00_0000, // s_load_dwordx8 s[8:15], s[6:7], 0x0
        0x7E06_0281, // v_mov_b32 v3, 1
        0x4A08_0300, // v_add_nc_u32 v4, v0, v1
        0x4A08_0504, // v_add_nc_u32 v4, v4, v2
        0x3408_0704, // v_lshlrev_b32 v4, v4, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF064_1110,
        0x0002_0400, // image_atomic_or v4, v[0:2], s[8:15] dmask:0x1 dim:SQ_RSRC_IMG_3D unorm
        0xBF81_0000, // s_endpgm
    ])
}

/// Threads of [`set_mask_bits`] along each side of a group.
pub const MASK_THREADS: u32 = 8;

/// A compute program in groups of [`MASK_THREADS`] squared: the thread at (x, y)
/// of the dispatch sets bit (x + y) mod 8 of texel (x, y) of a 2D picture
/// (`image_atomic_or`, as the title's hair and leaves do in their mask of 8 bits
/// a texel). Its user data is the table of an unordered 2D view.
pub fn set_mask_bits(options: Options) -> Result<HostShader, ShaderError> {
    // One user SGPR, then the group's x and y; the thread's place in it in v0 and v1.
    on_a_picture(options, 1 << 1 | 1 << 7 | 1 << 8 | 1 << 11, [MASK_THREADS, MASK_THREADS, 1], &[
        0xBE86_0300, // s_mov_b32 s6, s0
        0xBE87_0380, // s_mov_b32 s7, 0
        0xF40C_0203,
        0xFA00_0000, // s_load_dwordx8 s[8:15], s[6:7], 0x0
        0x8F01_8301, // s_lshl_b32 s1, s1, 3
        0x8F02_8302, // s_lshl_b32 s2, s2, 3
        0x4A00_0001, // v_add_nc_u32 v0, s1, v0
        0x4A02_0202, // v_add_nc_u32 v1, s2, v1
        0x4A04_0300, // v_add_nc_u32 v2, v0, v1
        0x3604_0487, // v_and_b32 v2, 7, v2
        0x7E06_0281, // v_mov_b32 v3, 1
        0x3404_0702, // v_lshlrev_b32 v2, v2, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF064_1108,
        0x0002_0200, // image_atomic_or v2, v[0:1], s[8:15] dmask:0x1 dim:SQ_RSRC_IMG_2D unorm
        0xBF81_0000, // s_endpgm
    ])
}

/// The compute program of `words` in groups of `threads`, whose one user SGPR
/// is the table of an unordered texture view.
fn on_a_picture(options: Options, rsrc2: u32, threads: [u32; 3], words: &[u32]) -> Result<HostShader, ShaderError> {
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo { rsrc2, threads }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let bytes = crate::dxbc::build(&[]);
    let c = Container::parse(&bytes)?;
    let p = ir::build(&native.code, native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    emit_with(&c, &native, &p, &st, &io, &res, options)
}

/// A mesh program of a group of [`MESH_THREADS`], one triangle over the whole
/// target, whose attribute is the first texel of the finest level its view
/// shows. Its user data are the table of a 2D texture view.
pub fn textured_mesh(options: Options) -> Result<HostShader, ShaderError> {
    let words = [
        0xD765_0001u32, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0x0001_00C1,
        0x3604_0281, // v_and_b32 v2, 1, v1
        0x3606_0282, // v_and_b32 v3, 2, v1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x7E06_0D03, // v_cvt_f32_u32 v3, v3
        0x1008_04F6, // v_mul_f32 v4, 4.0, v2
        0x0608_08F3, // v_add_f32 v4, -1.0, v4
        0x1010_06F4, // v_mul_f32 v8, 2.0, v3
        0x0610_10F3, // v_add_f32 v8, -1.0, v8
        0x7E0C_02F0, // v_mov_b32 v6, 0.5
        0x7E0E_02F2, // v_mov_b32 v7, 1.0
        0xBE8C_0308, // s_mov_b32 s12, s8
        0xBE8D_0380, // s_mov_b32 s13, 0
        0xF40C_0406,
        0xFA00_0000, // s_load_dwordx8 s[16:23], s[12:13], 0x0
        0x7E1C_0280, // v_mov_b32 v14, 0
        0x7E1E_0280, // v_mov_b32 v15, 0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xF000_1F08,
        0x0004_0A0E, // image_load v[10:13], v[14:15], s[16:23] dmask:0xf dim:2D unorm
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E12_02FF, // v_mov_b32 v9, 0 | 1 << 10 | 2 << 20
        0x0020_0400,
        0xF800_020F, // exp param0 v10, v11, v12, v13
        0x0D0C_0B0A,
        0xF800_0941, // exp prim v9, off, off, off done
        0x0000_0009,
        0xF800_08CF, // exp pos0 v4, v8, v6, v7 done
        0x0706_0804,
        0xBF81_0000, // s_endpgm
    ];
    let native = NativeProgram {
        stage: HwStage::Ms,
        wave64: false,
        vgprs: 16,
        layout: vec![RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 }],
        used: vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Ms(MeshIo {
            outputs: vec![VsOutput { usage: Usage::Generic, row: 1, param: 0, fp16: false, pack2: false }],
            clip_cntl: 0,
            threads: MESH_THREADS,
            max_vertices: MESH_THREADS,
            max_primitives: MESH_THREADS,
            topology: 2,
            lds_bytes: 0,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let osg1 = container::signature(&[element("SV_Position", 3, 0, 0), element("TEXCOORD", 0, 0, 1)], false);
    let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
    let c = Container::parse(&bytes)?;
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    emit_with(&c, &native, &p, &st, &io, &res, options)
}

/// The container of a pixel program whose first colour is a mesh program's
/// attribute and whose second is the first texel of the finest level that
/// the 2D texture view at resource heap index `index` shows.
pub fn texture_pixel(index: u32) -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs.push(element("TEXCOORD", 0, 2, 1));
    s.outputs.push(element("SV_Target", 16, 0, 0));
    s.outputs.push(SigElement { index: 1, ..element("SV_Target", 16, 0, 1) });
    let b = s.entry;
    let at = s.m.i32(index);
    // (Kind 2, a 2D texture; four float channels.)
    let h = s.heap_handle(b, at, false, false, (2, 0x409));
    let (zero, iu) = (s.m.i32(0), s.m.undef(s.t.i32));
    let ret = s.t.res_ret;
    let r = s.op(b, "textureLoad.f32", Attr::ReadOnly, ret, 66, &[h, zero, zero, zero, iu, iu, iu, iu]);
    for c in 0..4u8 {
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), s.m.undef(s.t.i32)];
        let v = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), v];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        let texel = s.m.extract(b, r, u32::from(c));
        let args = [s.m.i32(1), s.m.i32(0), s.m.i8(c), texel];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The container of a compute program of 8 x 8 threads a group over three
/// 2D textures, written through the unordered views at places 1 to 3 of the
/// resource heap: a thread at (x, y) writes (x, y, x, y) to the first, reads
/// the second and writes half of what it read plus (x, y, x, y) back, reads
/// that again and writes the sum of both reads to the third. `own_reads`:
/// with `Options::own_reads`, for which the second's first read alone will do.
pub fn reads_its_own_texture(own_reads: bool) -> Vec<u8> {
    reads_its_own_texture_at(own_reads, None)
}

/// Like [`reads_its_own_texture`] for a Texture2DArray UAV. The layer
/// index is relative to the view, not the texture's first slice.
pub fn reads_its_own_texture_array(own_reads: bool, layer: u32) -> Vec<u8> {
    reads_its_own_texture_at(own_reads, Some(layer))
}

fn reads_its_own_texture_at(own_reads: bool, layer: Option<u32>) -> Vec<u8> {
    let _reads = super::shader::OwnReadsScope::new(own_reads);
    let mut s = Shader::new(false);
    s.threads = Some([8, 8, 1]);
    s.flags |= super::shader::flags::TYPED_UAV_LOADS;
    let b = s.entry;
    let kind = if layer.is_some() { 7 } else { 2 };
    let [first, own, sums] = [1, 2, 3].map(|place| {
        let at = s.m.i32(place);
        s.heap_handle(b, at, false, false, (kind | 1 << 12, 0x409))
    });
    let iu = s.m.undef(s.t.i32);
    let slice = layer.map_or(iu, |v| s.m.i32(v));
    let at = [0, 1].map(|axis| {
        let axis = s.m.i32(axis);
        s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[axis])
    });
    let place = at.map(|v| s.m.cast(b, Cast::UiToFp, v, s.t.f32));
    let store = |s: &mut Shader, h: V, v: [V; 4]| {
        let all = s.m.i8(15);
        let args = [h, at[0], at[1], slice, v[0], v[1], v[2], v[3], all];
        s.op(b, "textureStore.f32", Attr::NoUnwind, s.t.void, 67, &args);
    };
    let load = |s: &mut Shader, h: V| -> [V; 4] {
        let ret = s.t.res_ret;
        let r = s.op(b, "textureLoad.f32", Attr::ReadOnly, ret, 66, &[h, iu, at[0], at[1], slice, iu, iu, iu]);
        std::array::from_fn(|c| s.m.extract(b, r, c as u32))
    };
    let xy = [place[0], place[1], place[0], place[1]];
    store(&mut s, first, xy);
    let old = load(&mut s, own);
    let half = s.m.f32(0.5f32.to_bits());
    let new = std::array::from_fn(|c| {
        let h = s.m.bin(b, Bin::Mul, old[c], half);
        s.m.bin(b, Bin::Add, h, xy[c])
    });
    store(&mut s, own, new);
    let again = load(&mut s, own);
    let sum = std::array::from_fn(|c| s.m.bin(b, Bin::Add, old[c], again[c]));
    store(&mut s, sums, sum);
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The threads of [`raw_reads`]'s group, the views it reads, the dwords a
/// thread stores for each of them and those it stores in all.
pub const RAW_READ_THREADS: usize = 32;
pub const RAW_READ_VIEWS: usize = 6;
pub const RAW_READ_DWORDS: usize = 28;
pub const RAW_READ_ROW: usize = RAW_READ_VIEWS * RAW_READ_DWORDS + 4;

/// The container of a compute program that reads the buffer views at places
/// 1 to [`RAW_READ_VIEWS`] of the resource heap, four dwords a read: as raw
/// ones thread `t` at byte `4 t`, at byte 40 and at byte 16384; as ones of
/// 12-byte elements at byte 8 of element `t`, at byte 4 of elements 3 and
/// 1365, and with `wild` of element `0x55555555 + t`, whose bytes wrap to
/// the view's start in 32 bits (without, of element `t`). Last it reads
/// element `t` of the typed view at the next place. It stores them, a view
/// after another and a thread after another, to root UAV `u0` in
/// [`super::ROOT_CBV_SPACE`]. `own_checks`: as
/// `Options::mesh_pull_own_checks` has a compute form, with the part
/// `emit::own_checks` takes out.
pub fn raw_reads(own_checks: bool, wild: bool) -> Vec<u8> {
    let _checks = super::shader::OwnChecksScope::new(own_checks);
    let mut s = Shader::new(false);
    s.threads = Some([RAW_READ_THREADS as u32, 1, 1]);
    let (b, i32t, void, ret) = (s.entry, s.t.i32, s.t.void, s.t.res_ret);
    let thread = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let [two, four, eight, near, far] = [2, 4, 8, 40, 1 << 14].map(|k| s.m.i32(k));
    let [third, last, wraps] = [3, 1365, if wild { 0x5555_5555 } else { 0 }].map(|k| s.m.i32(k));
    let (undef, all) = (s.m.undef(i32t), s.m.i8(15));
    let own = s.m.bin(b, Bin::Shl, thread, two);
    let wraps = s.m.bin(b, Bin::Add, thread, wraps);
    let row = s.m.i32((RAW_READ_ROW * 4) as u32);
    let row = s.m.bin(b, Bin::Mul, thread, row);
    let out = s.root_uav_handle(0, false);
    let store = |s: &mut Shader, r: V, dword: usize| {
        let [x, y, z, w]: [V; 4] = std::array::from_fn(|c| {
            let x = s.m.extract(b, r, c as u32);
            s.m.cast(b, Cast::Bitcast, x, i32t)
        });
        let to = s.m.i32(4 * dword as u32);
        let to = s.m.bin(b, Bin::Add, row, to);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[out, to, undef, x, y, z, w, all, four]);
    };
    for view in 0..RAW_READ_VIEWS {
        let place = s.m.i32(1 + view as u32);
        let raw = s.heap_handle(b, place, false, false, (11, 0));
        let rows = s.heap_handle(b, place, false, false, (12, 12));
        let reads = [(raw, own, undef), (raw, near, undef), (raw, far, undef), (rows, thread, eight), (rows, third, four), (rows, last, four), (rows, wraps, four)];
        for (k, (h, at, element)) in reads.into_iter().enumerate() {
            let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, ret, 139, &[h, at, element, all, four]);
            store(&mut s, r, view * RAW_READ_DWORDS + 4 * k);
        }
    }
    let place = s.m.i32(1 + RAW_READ_VIEWS as u32);
    // (Kind 10, a typed buffer; four float channels.)
    let typed = s.heap_handle(b, place, false, false, (10, 0x409));
    let r = s.op(b, "bufferLoad.f32", Attr::ReadOnly, ret, 68, &[typed, thread, undef]);
    store(&mut s, r, RAW_READ_VIEWS * RAW_READ_DWORDS);
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The container of a pixel program whose colour is [`mesh`]'s attribute.
pub fn pixel() -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs.push(element("TEXCOORD", 0, 2, 1));
    s.outputs.push(element("SV_Target", 16, 0, 0));
    let b = s.entry;
    for c in 0..4u8 {
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), s.m.undef(s.t.i32)];
        let v = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), v];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The container of a pixel program whose colour is the channels `read` of
/// [`mesh`]'s attribute (bit `c`: channel `c`), and 0 in the others, which
/// it does not read.
pub fn pixel_reading(read: u8) -> Vec<u8> {
    pixel_reading_as(read, 2)
}

/// [`pixel_reading`] of the attribute not interpolated (the provoking
/// vertex's), so that a texel holds a vertex's value bit for bit.
pub fn pixel_reading_flat(read: u8) -> Vec<u8> {
    pixel_reading_as(read, 1)
}

fn pixel_reading_as(read: u8, interp: u8) -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs.push(SigElement { usage: read & 0xF, ..element("TEXCOORD", 0, interp, 1) });
    s.outputs.push(element("SV_Target", 16, 0, 0));
    let b = s.entry;
    let mut values = Vec::new();
    for c in 0..4u8 {
        values.push(if read >> c & 1 != 0 {
            let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), s.m.undef(s.t.i32)];
            s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args)
        } else {
            s.m.f32(0)
        });
    }
    for (c, v) in values.into_iter().enumerate() {
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c as u8), v];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The outputs of the vertices [`ring_writer`] copies: a position, an
/// attribute that is interpolated and two integers that are not.
fn copied() -> [SigElement; 3] {
    let flat = SigElement { index: 1, comp: 5, interp: 1, cols: 2, usage: 0b11, ..element("TEXCOORD", 0, 0, 2) };
    [element("SV_Position", 3, 4, 0), element("TEXCOORD", 0, 2, 1), flat]
}

/// The bytes of one of those vertices.
pub const COPIED_STRIDE: u32 = 40;

/// The plain vertex program of a pulled mesh program with those vertices.
pub fn copied_vertex() -> Vec<u8> {
    let outputs = copied();
    assert_eq!(super::lower::mesh::pull_layout(&outputs).1, COPIED_STRIDE);
    super::lower::mesh::pull_vertex(&outputs)
}

/// The container of a pixel program for them: its first colour is the
/// attribute, its second the two integers and the position's depth and w. As
/// in the title's translated ones, the barycentrics are loaded and not used.
pub fn copied_pixel() -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs.extend(copied());
    s.inputs.push(SigElement { row: None, cols: 3, usage: 0b110, ..element("SV_Barycentrics", 28, 2, 0) });
    s.flags |= super::shader::flags::BARYCENTRICS;
    s.outputs.push(element("SV_Target", 16, 0, 0));
    s.outputs.push(SigElement { index: 1, ..element("SV_Target", 16, 0, 1) });
    let b = s.entry;
    let input = |s: &mut Shader, id: u32, col: u8, float: bool| {
        let (name, ty) = if float { ("loadInput.f32", s.t.f32) } else { ("loadInput.i32", s.t.i32) };
        let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
        s.op(b, name, Attr::ReadNone, ty, 4, &args)
    };
    for col in 1..3 {
        input(&mut s, 3, col, true);
    }
    let mut colours = Vec::new();
    for col in 0..4 {
        colours.push(input(&mut s, 1, col, true));
    }
    for col in 0..2 {
        let v = input(&mut s, 2, col, false);
        colours.push(s.m.cast(b, Cast::UiToFp, v, s.t.f32));
    }
    for col in 2..4 {
        colours.push(input(&mut s, 0, col, true));
    }
    for (k, v) in colours.into_iter().enumerate() {
        let args = [s.m.i32(k as u32 / 4), s.m.i32(0), s.m.i8(k as u8 % 4), v];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The outputs of [`cell_vertex`]: a position and a number.
fn cell() -> [SigElement; 2] {
    let number = SigElement { comp: 5, interp: 1, cols: 1, usage: 1, ..element("TEXCOORD", 0, 0, 1) };
    [element("SV_Position", 3, 4, 0), number]
}

/// The bytes of a vertex [`cell_vertex`] reads: its outputs in turn.
pub const CELL_STRIDE: u32 = 20;

/// A vertex program that reads its outputs from the raw buffer at root SRV
/// [`super::PULL_RING`].
pub fn cell_vertex() -> Vec<u8> {
    let outputs = cell();
    assert_eq!(super::lower::mesh::pull_layout(&outputs).1, CELL_STRIDE);
    super::lower::mesh::pull_vertex(&outputs)
}

/// The container of a pixel program for it that draws into no target, as the
/// title's that sort volumes into a grid: it counts itself at its pixel of
/// board `n`, the number, in the raw buffer at root UAV 0, which has a dword a
/// pixel and boards of `across` by `down`.
pub fn cell_pixel(across: u32, down: u32) -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs.extend(cell());
    let b = s.entry;
    let undef = s.m.undef(s.t.i32);
    let zero = s.m.i32(0);
    let [x, y] = [0u8, 1].map(|col| {
        let args = [zero, zero, s.m.i8(col), undef];
        let v = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
        s.m.cast(b, Cast::FpToUi, v, s.t.i32)
    });
    let args = [s.m.i32(1), zero, s.m.i8(0), undef];
    let number = s.op(b, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &args);
    let mut at = number;
    for (times, more) in [(down, y), (across, x)] {
        let times = s.m.i32(times);
        let v = s.m.bin(b, Bin::Mul, at, times);
        at = s.m.bin(b, Bin::Add, v, more);
    }
    let four = s.m.i32(4);
    let at = s.m.bin(b, Bin::Mul, at, four);
    let marks = s.root_uav_handle(0, false);
    // (Operation 0 adds.)
    let args = [marks, zero, at, undef, undef, s.m.i32(1)];
    s.op(b, "atomicBinOp.i32", Attr::NoUnwind, s.t.i32, 78, &args);
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The container of a compute program that stands in for a mesh program's
/// compute form ([`super::pull_parts`]): slot `t` of its groups of
/// [`MESH_THREADS`] copies vertex `t` ([`COPIED_STRIDE`] bytes) and the three
/// indices of primitive `t` to where the draw's record says, from the raw
/// buffer at root SRV 0, which holds `slots` vertices and then the primitives.
/// Its root arguments are three addresses: that buffer's, the record's
/// ([`super::PULL_RECORD`]) and the ring's ([`super::PULL_RING`]).
pub fn ring_writer(slots: u32) -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([MESH_THREADS, 1, 1]);
    let b = s.entry;
    let (source, record) = (s.root_srv_handle(0), s.root_srv_handle(super::PULL_RECORD));
    let ring = s.root_uav_handle(super::PULL_RING, false);
    let (undef, void) = (s.m.undef(s.t.i32), s.t.void);
    let load = |s: &mut Shader, from: super::bitcode::V, at: super::bitcode::V, dwords: u8| {
        let args = [from, at, undef, s.m.i8((1 << dwords) - 1), s.m.i32(4)];
        let ret = s.t.res_ret_i32;
        let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &args);
        (0..dwords).map(|c| s.m.extract(b, r, u32::from(c))).collect::<Vec<_>>()
    };
    let store = |s: &mut Shader, at: super::bitcode::V, v: &[super::bitcode::V]| {
        let mut args = vec![ring, at, undef];
        args.extend(v);
        args.resize(7, undef);
        args.extend([s.m.i8((1 << v.len()) - 1), s.m.i32(4)]);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
    };
    let zero = s.m.i32(0);
    // The record's first three dwords: the vertices' and the indices' places
    // in bytes, the first vertex.
    let places = load(&mut s, record, zero, 3);
    let slot = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
    let place = |s: &mut Shader, base: super::bitcode::V, bytes: u32, more: u32| {
        let (bytes, more) = (s.m.i32(bytes), s.m.i32(more));
        let at = s.m.bin(b, Bin::Mul, slot, bytes);
        let at = s.m.bin(b, Bin::Add, at, more);
        s.m.bin(b, Bin::Add, at, base)
    };
    for (from, dwords) in [(0, 4), (16, 4), (32, 2)] {
        let at = place(&mut s, zero, COPIED_STRIDE, from);
        let v = load(&mut s, source, at, dwords);
        let at = place(&mut s, places[0], COPIED_STRIDE, from);
        store(&mut s, at, &v);
    }
    let at = place(&mut s, zero, super::PULL_INDEX_BYTES, slots * COPIED_STRIDE);
    let v = load(&mut s, source, at, 3);
    let v: Vec<_> = v.into_iter().map(|i| s.m.bin(b, Bin::Add, i, places[2])).collect();
    let at = place(&mut s, places[1], super::PULL_INDEX_BYTES, 0);
    store(&mut s, at, &v);
    s.m.terminate(b, Term::Ret);
    s.finish()
}

fn system(name: &str, kind: u8, row: u32) -> SigElement {
    SigElement { comp: 5, cols: 1, usage: 1, ..element(name, kind, 0, row) }
}

/// The container of a vertex program of rectangle lists: vertex `n` of
/// instance `i` is corner `n % 3` of rectangle `n / 3`, the right angle at
/// each of the three in turn, with places, a depth, a `w` and an attribute
/// that no float holds exactly, and its own number, flat. `by_itself`: with
/// `Options::rect_vertices`.
pub fn rectangles(by_itself: bool) -> Vec<u8> {
    let _rects = super::shader::RectVerticesScope::new(by_itself);
    let mut s = Shader::new(false);
    s.inputs.push(system("SV_VertexID", 1, 0));
    s.inputs.push(system("SV_InstanceID", 2, 1));
    s.outputs.push(element("SV_Position", 3, 4, 0));
    s.outputs.push(element("TEXCOORD", 0, 2, 1));
    s.outputs.push(SigElement { interp: 1, ..system("NUMBER", 0, 2) });
    let b = s.entry;
    let [n, instance] = [0, 1].map(|id| {
        let args = [s.m.i32(id), s.m.i32(0), s.m.i8(0), s.m.undef(s.t.i32)];
        s.op(b, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &args)
    });
    let three = s.m.i32(3);
    let rect = s.m.bin(b, Bin::UDiv, n, three);
    // Corner (n + n / 3) % 3: 0 the right angle, 1 beside it, 2 above it.
    let turned = s.m.bin(b, Bin::Add, n, rect);
    let turns = s.m.bin(b, Bin::UDiv, turned, three);
    let whole = s.m.bin(b, Bin::Mul, turns, three);
    let corner = s.m.bin(b, Bin::Sub, turned, whole);
    let [rect, instance, number] = [rect, instance, n].map(|v| s.m.cast(b, Cast::UiToFp, v, s.t.f32));
    // `at + rect * step + instance * shift`, and the far side `size` on.
    let mut line = |at: f32, step: f32, shift: f32| {
        let [at, step, shift] = [at, step, shift].map(|x| s.m.f32(x.to_bits()));
        let x = s.m.bin(b, Bin::Mul, rect, step);
        let y = s.m.bin(b, Bin::Mul, instance, shift);
        let x = s.m.bin(b, Bin::Add, x, at);
        s.m.bin(b, Bin::Add, x, y)
    };
    let (x0, y0) = (line(-0.91, 0.1037, 0.0313), line(-0.83, 0.0719, 0.2171));
    let (w, h) = (line(0.313, 0.0171, 0.0), line(0.117, 0.0293, 0.0));
    let (x1, y1) = (s.m.bin(b, Bin::Add, x0, w), s.m.bin(b, Bin::Add, y0, h));
    let [beside, above] = [1, 2].map(|k| {
        let k = s.m.i32(k);
        s.m.cmp(b, super::bitcode::pred::EQ, corner, k)
    });
    let (x, y) = (s.m.select(b, beside, x1, x0), s.m.select(b, above, y1, y0));
    let mut by = |v: V, k: f32, plus: f32| {
        let [k, plus] = [k, plus].map(|x| s.m.f32(x.to_bits()));
        let v = s.m.bin(b, Bin::Mul, v, k);
        s.m.bin(b, Bin::Add, v, plus)
    };
    let (z, wide) = (by(number, 0.00713, 0.0371), by(number, 0.00317, 1.0));
    let of = [by(x, 1.37, 0.11), by(y, 0.77, 0.0), by(number, 0.1, 0.0)];
    let product = s.m.bin(b, Bin::Mul, x, y);
    for (id, v) in [[x, y, z, wide], [of[0], of[1], of[2], product]].into_iter().enumerate() {
        for (c, v) in v.into_iter().enumerate() {
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(c as u8), v];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        }
    }
    let args = [s.m.i32(2), s.m.i32(0), s.m.i8(0), n];
    s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &args);
    s.m.terminate(b, Term::Ret);
    s.finish()
}

/// The container of a pixel program whose first colour is [`rectangles`]'
/// attribute and whose second is its number; without `attributes`, for any
/// program: a single colour, the pixel's place and depth.
pub fn rectangles_pixel(attributes: bool) -> Vec<u8> {
    let mut s = Shader::new(true);
    if attributes {
        s.inputs.push(element("TEXCOORD", 0, 2, 1));
        s.inputs.push(SigElement { interp: 1, ..system("NUMBER", 0, 2) });
        s.outputs.push(element("SV_Target", 16, 0, 0));
        s.outputs.push(SigElement { index: 1, ..element("SV_Target", 16, 0, 1) });
    } else {
        s.inputs.push(element("SV_Position", 3, 4, 0));
        s.outputs.push(element("SV_Target", 16, 0, 0));
    }
    let b = s.entry;
    for c in 0..4u8 {
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), s.m.undef(s.t.i32)];
        let v = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(c), v];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        if attributes {
            let args = [s.m.i32(1), s.m.i32(0), s.m.i8(0), s.m.undef(s.t.i32)];
            let n = s.op(b, "loadInput.i32", Attr::ReadNone, s.t.i32, 4, &args);
            let n = s.m.cast(b, Cast::UiToFp, n, s.t.f32);
            let args = [s.m.i32(1), s.m.i32(0), s.m.i8(c), n];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        }
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}
