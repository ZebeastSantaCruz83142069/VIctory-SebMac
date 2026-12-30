//! An observed one-output shader can be requested with a blend state
//! that requires two outputs. There is no defined secondary color in that
//! case. Restore the original state only for exact, verified pack pairs.
//! Keep the title key, all shader bytes and all unrelated state unchanged.

use super::{Arc, GraphicsState, Raster, RenderTargets, Shader, blend_word, mtl};
use victory_shader::{Container, FourCC};

// (DXGI format, listed key, original pack key). A pair is admitted only
// after Prebuild::listed_alternative on that pack record reproduces the
// exact runtime key, including all shaders and the complete graphics state.
// Both RGB and alpha use SRC_ALPHA, INV_SRC_ALPHA, ADD in the original.
const VERIFIED: &[(i32, &str, &str)] = &[(
    10,
    "22b3807dbcc21fc2868256a7434511d6",
    "894e48050b769813f669f7fbd2b4617f",
)];

fn original<'a>(pairs: &'a [(i32, &str, &'a str)], dxgi: i32, listed: &str) -> Option<&'a str> {
    let mut hits = pairs.iter().filter(|(f, k, _)| *f == dxgi && *k == listed);
    let &(_, _, pack) = hits.next()?;
    (hits.next().is_none() && pack != listed).then_some(pack)
}

// OSG1 has a header and exactly one 32-byte record here. The write mask
// byte is inverted on output. Reject partial channels, duplicate
// signatures, alternate layouts, extra targets, depth and coverage.
fn single_color(fragment: &[u8]) -> Option<()> {
    let c = Container::parse(fragment).ok()?;
    let mut signatures = c.parts.iter().filter(|p| p.fourcc == FourCC::OSG1);
    let sig = signatures.next()?.data;
    if signatures.next().is_some()
        || c.part(FourCC(*b"OSGN")).is_some()
        || c.part(FourCC(*b"OSG5")).is_some()
    {
        return None;
    }
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(sig.get(at..at + 4)?.try_into().ok()?))
    };
    let name = word(12)? as usize;
    if word(0)? != 1
        || word(4)? != 8
        || word(8)? != 0
        || name < 40
        || word(16)? != 0
        || word(20)? != 64
        || word(24)? != 3
        || word(28)? != 0
        || word(32)? != 15
        || word(36)? != 0
        || !sig.get(name..)?.starts_with(b"SV_Target\0")
    {
        return None;
    }
    Some(())
}

// Resolve the title state once. A merged translation has its own output
// signature and must agree with the base, just like an unlinked pull.
pub(super) fn resolve(
    shaders: &[Arc<Shader>],
    g: &GraphicsState,
    t: &mut RenderTargets,
    raster: &mut Raster,
    fragment: Option<&[u8]>,
    merged_base: Option<&Raster>,
) -> Option<()> {
    resolve_with(VERIFIED, shaders, g, t, raster, fragment, merged_base)
}

fn resolve_with(
    pairs: &[(i32, &str, &str)],
    shaders: &[Arc<Shader>],
    g: &GraphicsState,
    t: &mut RenderTargets,
    raster: &mut Raster,
    fragment: Option<&[u8]>,
    merged_base: Option<&Raster>,
) -> Option<()> {
    if let Some(base) = merged_base {
        inherit(t, base, fragment)?;
    } else if t.blend[0] == dual_blend()
        && let Some((listed, original)) = recover(pairs, shaders, g, t, fragment)
    {
        tracing::info!(%listed, %original, "metal: restored the recorded alpha blend of a single-output program");
    }
    raster.blend = t.blend[0];
    Some(())
}

// No conversion or output inspection for an unchanged blend. A mismatch
// can only inherit the one proven transition. Refuse the optional variant
// if its translated fragment no longer writes exactly the same target.
pub(super) fn inherit(t: &mut RenderTargets, base: &Raster, fragment: Option<&[u8]>) -> Option<()> {
    if t.blend[0] == base.blend {
        return Some(());
    }
    if base.blend != source_alpha() {
        return None;
    }
    restore(t, fragment?)
}

#[cold]
fn recover<'a>(
    pairs: &'a [(i32, &str, &'a str)],
    shaders: &[Arc<Shader>],
    g: &GraphicsState,
    t: &mut RenderTargets,
    fragment: Option<&[u8]>,
) -> Option<(String, &'a str)> {
    if g.targets.NumRenderTargets != 1
        || !g.blend.IndependentBlendEnable.as_bool()
        || g.blend.RenderTarget[0].LogicOpEnable.as_bool()
        || g.blend.RenderTarget[1..]
            .iter()
            .any(|b| b.RenderTargetWriteMask != 0)
        || shaders
            .iter()
            .any(|s| s.is_coverage() || s.options.is_some_and(|o| o.lod_mask))
    {
        return None;
    }
    let listed = super::super::make::key(shaders, Some(g));
    let pack = original(pairs, g.targets.RTFormats[0].0, &listed)?;
    restore(t, fragment?)?;
    Some((listed, pack))
}

fn source_alpha() -> u64 {
    blend_word(true, [4, 5, 0], [4, 5, 0], 15)
}

fn dual_blend() -> u64 {
    blend_word(true, [1, 15, 0], [1, 17, 0], 15)
}

fn restore(t: &mut RenderTargets, fragment: &[u8]) -> Option<()> {
    if t.samples != 1
        || t.alpha_to_coverage
        || !matches!(t.colors[0], mtl::RG11B10_FLOAT | mtl::RGBA16_FLOAT)
        || t.colors[1..].iter().any(|&f| f != 0)
        || t.blend[0] != dual_blend()
    {
        return None;
    }
    single_color(fragment)?;
    // MTLBlendFactorSourceAlpha, OneMinusSourceAlpha, Add in both
    // equations. The bridge derives dual=0 and the matching IR cache key.
    t.blend[0] = source_alpha();
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(format: u64) -> RenderTargets {
        let mut t = RenderTargets {
            samples: 1,
            topology: 3,
            ..Default::default()
        };
        t.colors[0] = format;
        t.blend[0] = dual_blend();
        t
    }

    #[test]
    fn listed_alpha_requires_one_proven_pair_and_the_matching_format() {
        let rows = [(10, "listed", "original"), (26, "other", "second")];
        assert_eq!(original(&rows, 10, "listed"), Some("original"));
        assert_eq!(original(&rows, 26, "other"), Some("second"));
        assert_eq!(original(&rows, 26, "listed"), None);
        assert_eq!(original(&rows, 10, "original"), None);
        assert_eq!(original(&[], 10, "listed"), None);
        assert_eq!(original(&[rows[0], rows[0]], 10, "listed"), None);
        assert_eq!(original(&[(10, "same", "same")], 10, "same"), None);
    }

    #[test]
    fn listed_alpha_mesh_state_reaches_raster_merged_and_pull() {
        use super::super::super::{ListedVariant, Prebuild};
        use super::super::graphics;
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

        let mut g = GraphicsState::default();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let b = &mut g.blend.RenderTarget[0];
        b.BlendEnable = true.into();
        b.SrcBlend = D3D12_BLEND_SRC_ALPHA;
        b.SrcBlendAlpha = D3D12_BLEND_SRC_ALPHA;
        b.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        b.DestBlendAlpha = D3D12_BLEND_INV_SRC_ALPHA;
        let (expected, .., expected_raster) = graphics(&g).unwrap();
        let pack = Prebuild {
            shaders: vec![
                Arc::new(Shader::new("mesh", b"synthetic mesh")),
                Arc::new(Shader::new("pixel", b"synthetic pixel")),
            ],
            graphics: Some(Box::new(g)),
        };
        let original = pack.key();
        let (kind, listed) = pack.listed_alternative().unwrap();
        assert_eq!(kind, ListedVariant::DualSource);
        let key = listed.key();
        let pairs = [(10, key.as_str(), original.as_str())];
        let g = listed.graphics.as_deref().unwrap();
        let shaders = &listed.shaders;
        let (raw, .., raw_raster) = graphics(g).unwrap();
        assert_eq!(raw.blend[0], dual_blend());
        assert_ne!(expected.blend, raw.blend);

        let outputs = |count: u32| {
            let mut words = vec![count, 8];
            for i in 0..count {
                words.extend([0, 8 + 32 * count, i, 64, 3, i, 15, 0]);
            }
            let mut sig: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            sig.extend_from_slice(b"SV_Target\0");
            victory_shader::dxbc::build(&[(FourCC::OSG1, &sig)])
        };
        let (one, two) = (outputs(1), outputs(2));
        let pixel = Some(one.as_slice());
        let (mut base, mut raster) = (raw, raw_raster);
        // The synthetic pair is absent from the real proof table.
        resolve(shaders, g, &mut base, &mut raster, pixel, None).unwrap();
        assert_eq!((base.blend, raster), (raw.blend, raw_raster));
        resolve_with(&pairs, shaders, g, &mut base, &mut raster, pixel, None).unwrap();
        assert_eq!((base.blend, raster), (expected.blend, expected_raster));
        assert_eq!(listed.key(), key, "the title key must not change");

        let (mut merged, mut merged_raster) = (raw, raw_raster);
        resolve(
            shaders,
            g,
            &mut merged,
            &mut merged_raster,
            pixel,
            Some(&raster),
        )
        .unwrap();
        assert_eq!((merged.blend, merged_raster), (base.blend, raster));
        let mut pull = raw;
        inherit(&mut pull, &raster, pixel).unwrap();
        assert_eq!(pull.blend, expected.blend);

        for other in [None, Some(two.as_slice())] {
            let (mut targets, mut out) = (raw, raw_raster);
            // Never rewrite a real dual output. A corrected base paired
            // with incompatible variant outputs keeps its own draw.
            resolve_with(&pairs, shaders, g, &mut targets, &mut out, other, None).unwrap();
            assert_eq!((targets.blend, out), (raw.blend, raw_raster));
            assert!(resolve(shaders, g, &mut targets, &mut out, other, Some(&raster)).is_none());
            assert!(inherit(&mut targets, &raster, other).is_none());
            assert_eq!((targets.blend, out), (raw.blend, raw_raster));
            inherit(&mut targets, &raw_raster, other).unwrap();
            assert_eq!(targets.blend, raw.blend);
        }
        let mut unrelated = raster;
        unrelated.blend ^= 1;
        let mut targets = raw;
        assert!(inherit(&mut targets, &unrelated, pixel).is_none());
        assert_eq!(targets.blend, raw.blend);
    }

    #[test]
    fn listed_alpha_restores_only_a_complete_primary_once() {
        use victory_shader::dxbc;
        let mut sig = [1u32, 8, 0, 40, 0, 64, 3, 0, 15, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        sig.extend_from_slice(b"SV_Target\0");
        let make = |s: &[u8]| dxbc::build(&[(FourCC::OSG1, s)]);
        let ps = make(&sig);
        let first = state(mtl::RGBA16_FLOAT);
        let check = |mut t: RenderTargets, fragment: &[u8]| {
            let before = t.blend;
            assert!(restore(&mut t, fragment).is_none());
            assert_eq!(t.blend, before);
        };
        for i in 0..sig.len() {
            check(first, &make(&sig[..i]));
        }
        for at in [0, 4, 8, 12, 16, 20, 24, 28, 32, 33, 36, 40] {
            let mut bad = sig.clone();
            bad[at] ^= 1;
            check(first, &make(&bad));
        }
        check(
            first,
            &dxbc::build(&[(FourCC::OSG1, &sig), (FourCC::OSG1, &sig)]),
        );
        for other in [*b"OSGN", *b"OSG5"] {
            check(
                first,
                &dxbc::build(&[(FourCC::OSG1, &sig), (FourCC(other), &sig)]),
            );
        }
        for bit in [0, 1, 6, 11, 14, 19, 24, 27] {
            let mut t = first;
            t.blend[0] ^= 1 << bit;
            check(t, &ps);
        }
        check(
            RenderTargets {
                samples: 4,
                ..first
            },
            &ps,
        );
        check(
            RenderTargets {
                alpha_to_coverage: true,
                ..first
            },
            &ps,
        );
        check(
            RenderTargets {
                colors: [first.colors[0]; 8],
                ..first
            },
            &ps,
        );
        check(state(mtl::RGBA8_UNORM), &ps);
        for format in [mtl::RG11B10_FLOAT, mtl::RGBA16_FLOAT] {
            let mut t = state(format);
            assert!(restore(&mut t, &ps).is_some());
            assert_eq!(t.blend[0], blend_word(true, [4, 5, 0], [4, 5, 0], 15));
            check(t, &ps);
        }
    }

    // Exercise the output check and the actual one-source
    // conversion on the bridge. The pack permission check above is tested
    // separately. No proprietary shaders or title data are used here.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn listed_alpha_recovery_draws_every_pixel_of_both_float_targets() {
        use crate::metal::{self, Program, Stream, TextureArgs, stream};
        use std::time::Duration;
        use victory_shader::emit::root::{
            Param, ParamKind, RootLayout, Visibility, with_root_signature,
        };
        const VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-vs.dxil"));
        const PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-ps.dxil"));
        const DUAL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-dual.dxil"));
        const FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-draw-four.dxil"));
        let Some(m) = metal::metal() else {
            println!(
                "SKIPPED listed_alpha_recovery_draws_every_pixel_of_both_float_targets: no Metal bridge"
            );
            return;
        };
        let root = RootLayout {
            params: vec![Param {
                kind: ParamKind::Constants { dwords: 4 },
                register: 0,
                space: 0,
                visibility: Visibility::Pixel,
            }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(false),
        };
        let vs = with_root_signature(VS, &root.for_stage(Visibility::Vertex).serialize()).unwrap();
        let ps = with_root_signature(PS, &root.for_stage(Visibility::Pixel).serialize()).unwrap();
        assert!(single_color(&ps).is_some());
        assert!(single_color(DUAL).is_none() && single_color(FOUR).is_none());
        let before = m.errors();
        for format in [mtl::RG11B10_FLOAT, mtl::RGBA16_FLOAT] {
            let mut t = state(format);
            let render =
                |t: &RenderTargets| m.render_pipeline(Program::Vertex(&vs), Some(&ps), t, &[]);
            assert!(restore(&mut t, &ps).is_some());
            let pipeline = render(&t).expect("render with the original alpha state");
            let texture = m
                .texture(TextureArgs {
                    kind: 2,
                    format,
                    width: 64,
                    height: 64,
                    usage: 1 | 4,
                    storage: 0,
                    ..Default::default()
                })
                .expect("color target");
            // S.a=0 preserves D, S.a=1 writes S. At S.a=1/2 the exact
            // result is (5/16, 1/4, 1/4, 7/16), including alpha itself.
            // All are exactly representable in both target formats.
            for (alpha, halves) in [
                (0.0f32, [0x3800u16, 0x3400, 0x3000, 0x3600]),
                (0.5, [0x3500, 0x3400, 0x3400, 0x3700]),
                (1.0, [0x3000, 0x3400, 0x3600, 0x3c00]),
            ] {
                let color = [0.125, 0.25, 0.375, alpha];
                let args: Vec<u8> = color.into_iter().flat_map(f32::to_le_bytes).collect();
                let mut s = Stream::default();
                let a = stream::Attachment {
                    texture: texture.handle,
                    load: 1,
                    ..Default::default()
                };
                s.pass(
                    &[(a, [0.5, 0.25, 0.125, 0.375])],
                    None,
                    None,
                    (64, 64),
                    1,
                    1,
                );
                s.render_pipeline(pipeline.handle, 0);
                s.raster(0, 0, 0, [0.0; 3], 0);
                s.viewports(&[[0.0, 0.0, 64.0, 64.0, 0.0, 1.0]]);
                s.scissors(&[[0, 0, 64, 64]]);
                s.args(stream::RenderStage::Fragment, (0, 0), &args);
                s.draw(3, 0, 3, 1, 0);
                s.end_pass();
                let serial = m.submit(&mut s).expect("submit alpha test");
                assert!(m.wait(serial, Duration::from_secs(5)) >= serial);
                let expected: Vec<u8> = if format == mtl::RGBA16_FLOAT {
                    halves.into_iter().flat_map(u16::to_le_bytes).collect()
                } else {
                    let [r, g, b, _] = halves.map(u32::from);
                    ((r >> 4) | ((g >> 4) << 11) | ((b >> 5) << 22))
                        .to_le_bytes()
                        .to_vec()
                };
                let mut got = vec![0u8; 4096 * expected.len()];
                m.texture_region(
                    texture.handle,
                    false,
                    (64, 64),
                    got.as_mut_ptr(),
                    64 * expected.len(),
                );
                for (index, pixel) in got.chunks_exact(expected.len()).enumerate() {
                    assert_eq!(
                        pixel,
                        expected.as_slice(),
                        "format={format} alpha={alpha} pixel={index}"
                    );
                }
            }
            m.release(texture.handle);
            m.release(pipeline.handle);
        }
        assert_eq!(m.errors(), before);
    }
}
