//! mac: the pixel program of a pipeline that has none, for its draws under
//! a mask of the quad's pixels (the console's `OMSetSampleMaskX`): it writes
//! nothing and discards the pixels [`USER_LOD_MASK`] leaves out, as
//! [`Options::lod_mask`](super::Options::lod_mask) has the title's own pixel
//! programs do. Without it a depth-only draw leaves depth where its colour
//! draw, which obeys the mask, leaves nothing, and what the mask makes room
//! for is hidden behind that depth.
//!
//! After WinMac pull request 522 (hugomoran159, GPL-3.0-or-later,
//! `quad_mask_ps`), which has a program for each mask; here the mask is the
//! draw's, one dword of user data.

use super::bitcode::{Attr, Bin, Cast, Term, pred};
use super::container::SigElement;
use super::shader::Shader;
use super::{HostShader, USER_LOD_MASK, UserData};
use crate::native::{HwStage, RootType};

/// The program. Its one dword of user data is [`USER_LOD_MASK`]'s: bit `i`
/// keeps pixel `i` of each quad, `(x & 1) | (y & 1) << 1`.
pub fn coverage_ps() -> HostShader {
    let mut s = Shader::new(true);
    let b = s.entry;
    s.inputs.push(SigElement {
        name: "SV_Position".into(),
        index: 0,
        kind: 3,
        comp: 9,
        interp: 4,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0b11,
        half: false,
    });
    let mask = UserData { index: 0, slot: 0, root: RootType::Other(USER_LOD_MASK), dword: 0 };
    s.user_data = mask.index + 1;
    let table = s.user_data_handle();
    let zero = s.m.i32(0);
    let row = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[table, zero]);
    let bits = s.m.extract(b, row, 0);
    let one = s.m.i32(1);
    let parity = [0u8, 1].map(|col| {
        let args = [zero, zero, s.m.i8(col), s.m.undef(s.t.i32)];
        let at = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
        let at = s.m.cast(b, Cast::FpToUi, at, s.t.i32);
        s.m.bin(b, Bin::And, at, one)
    });
    let y = s.m.bin(b, Bin::Shl, parity[1], one);
    let pixel = s.m.bin(b, Bin::Or, parity[0], y);
    let kept = s.m.bin(b, Bin::LShr, bits, pixel);
    let kept = s.m.bin(b, Bin::And, kept, one);
    let left_out = s.m.cmp(b, pred::EQ, kept, zero);
    s.op(b, "discard", Attr::NoUnwind, s.t.void, 82, &[left_out]);
    s.m.terminate(b, Term::Ret);
    HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![mask],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_srv_bytes: Vec::new(),
        memory: false,
        memory_writes: false,
        view_addresses: false,
        heap: false,
        heap_writes: false,
        view_marks: false,
        host_reads: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxbc::{Container, FourCC};

    /// It reads the position and the mask, writes nothing, and does not ask
    /// for the depth test before it.
    #[test]
    fn it_reads_the_position_and_the_mask_alone() {
        let ps = coverage_ps();
        assert_eq!(ps.user_data_dwords(), 4);
        assert_eq!(ps.user_data[0].root, RootType::Other(USER_LOD_MASK));
        let c = Container::parse(&ps.dxil).expect("a container");
        assert!(c.part(FourCC::DXIL).is_some());
        let elements = |part| super::super::signature(c.part(part).expect("a signature").data).expect("elements");
        let inputs = elements(FourCC::ISG1);
        assert_eq!(inputs.iter().map(|e| e.kind).collect::<Vec<_>>(), [3], "the position alone");
        assert!(elements(FourCC::OSG1).is_empty(), "no outputs");
        // The early depth-stencil flag of the features it uses.
        let flags = u64::from_le_bytes(c.part(FourCC::SFI0).expect("the features").data[..8].try_into().unwrap());
        assert_eq!(flags & 0x2000, 0);
    }
}
