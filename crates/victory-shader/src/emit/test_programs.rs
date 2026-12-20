//! Hand-assembled programs for the tests of other crates (feature
//! `test-programs`; in no build of the runtime).

use super::bitcode::{Attr, Term};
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
    let words = [
        0xD765_0001u32, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0x0001_00C1,
        0x7E04_0505, // v_readfirstlane_b32 s2, v5: the group times the stride
        0x9002_8502, // s_lshr_b32 s2, s2, 5
        0x3604_0281, // v_and_b32 v2, 1, v1
        0x3606_0282, // v_and_b32 v3, 2, v1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x7E06_0D03, // v_cvt_f32_u32 v3, v3
        0x1008_0408, // v_mul_f32 v4, s8, v2
        0x0608_0809, // v_add_f32 v4, s9, v4
        0x1010_0608, // v_mul_f32 v8, s8, v3
        0x0610_100A, // v_add_f32 v8, s10, v8
        0x7E0C_02FF, // v_mov_b32 v6, z
        z.to_bits(),
        0x7E0E_02F2, // v_mov_b32 v7, 1.0
        0x7E14_0C02, // v_cvt_f32_u32 v10, s2
        0x7E16_0D01, // v_cvt_f32_u32 v11, v1
        0x7E18_020B, // v_mov_b32 v12, s11
        0x7E1A_0208, // v_mov_b32 v13, s8
        0x3812_02FF, // v_or_b32 v9, 1 << 10 | 2 << 20, v1
        0x0020_0400,
        0xF800_020F, // exp param0 v12, v10, v11, v13
        0x0D0B_0A0C,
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
        layout: vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 }],
        used: vec![],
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

/// [`read_and_store`] with `make` between the two: v2 is the dword read, v2
/// to v5 are stored.
fn read_make_and_store(make: &[u32], options: Options) -> Result<HostShader, ShaderError> {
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
    words.extend(make);
    words.extend([
        0xE01C_2000,
        0x8002_0206, // buffer_store_format_xyzw v[2:5], v6, s[8:11], 0 idxen
        0xBF81_0000, // s_endpgm
    ]);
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
        vgprs: 8,
        layout: vec![param(0, RootType::Table), param(1, RootType::Table), param(2, RootType::Constants), param(3, RootType::Constants)],
        used: vec![view(0, ResourceType::Uav), view(1, ResourceType::Srv)],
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
