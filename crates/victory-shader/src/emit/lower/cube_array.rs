//! Reads of a cube array (`emit::Options::cube_arrays`, `VICTORY_CUBE_ARRAYS=1`).
//!
//! The console has one image dimension, "2D array", for a plain array and for an array of cubes; its code names a
//! texel of the second by the coordinates on a face (`v_cubesc`, `v_cubetc`) and the face plus 8 times the cube
//! (`v_cubeid` and an add). Nothing in the instruction says which it is. The host has a texture type for each, and the
//! title's view is of a cube array, so a program that reads it as a 2D array names a texture of the wrong type.
//!
//! The title does this in [`PROGRAMS`] only: a lamp past about 80 m is drawn as a light volume, and its pixel program
//! takes the shape of the lamp's light from an array of cubes, one a shape. From the WinMac port's 57c102c6 (its #699)
//! by Petre (kali113), GPL-3.0-or-later; its list of programs is from earlier projects of the same license.

use super::*;

/// The programs that read a cube array, by the first 16 hex digits of their container's BLAKE3 (as the shader cache
/// names them): the title's point and capsule light volumes, on surfaces, in mist and under water. Each has one
/// `image_sample_lz` of the console's 2D array dimension.
const PROGRAMS: [&str; 6] = [
    "55e52a40b5d79b20", // PSPointLight
    "a885ba5d98ce46bf", // PSCapsuleLight
    "5d4389902b7a1230", // PSPointLightAtmosphericVolumetric
    "84d690628d0f4d29", // PSCapsuleLightAtmosphericVolumetric
    "3418d12baef02f3c", // PSPointLightUnderwaterVolumetric
    "9ef4880c6edb2123", // PSCapsuleLightUnderwaterVolumetric
];

/// Whether the program whose container has the BLAKE3 `hash` (its first 16 hex digits) reads a cube array: what a
/// caller sets `emit::Options::cube_arrays` by.
pub fn reads_cube_array(hash: &str) -> bool {
    PROGRAMS.contains(&hash)
}

impl Lower<'_> {
    /// Whether an access `name` of the console's 2D array dimension is one of a cube array ([`Mac::cube_arrays`]):
    /// the sample at level 0, the one form the listed programs have. The mesh program a listed pixel program is
    /// translated with (`emit::translate_linked`) reads its own arrays as before.
    pub(super) fn reads_cube_array(&self, name: &str) -> bool {
        self.x.mac.cube_arrays && matches!(self.x.native.stage, HwStage::Ps | HwStage::Cs) && name == "image_sample_lz"
    }

    /// The face and the cube, as floats, of a cube array's third coordinate: the face plus 8 times the cube.
    pub(super) fn cube_of_layer(&mut self, layer: V) -> (V, V) {
        let (c, i32t, f32t) = (self.cur, self.s.t.i32, self.s.t.f32);
        let (three, seven) = (self.s.m.i32(3), self.s.m.i32(7));
        let n = self.s.m.cast(c, Cast::FpToUi, layer, i32t);
        let face = self.s.m.bin(c, Bin::And, n, seven);
        let cube = self.s.m.bin(c, Bin::LShr, n, three);
        (self.s.m.cast(c, Cast::UiToFp, face, f32t), self.s.m.cast(c, Cast::UiToFp, cube, f32t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_programs_read_a_cube_array() {
        for (n, hash) in PROGRAMS.iter().enumerate() {
            assert!(hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{hash}");
            assert!(!PROGRAMS[..n].contains(hash), "{hash} twice");
            assert!(reads_cube_array(hash));
        }
        assert!(!reads_cube_array("55e52a40b5d79b21") && !reads_cube_array(""));
    }
}
