//! mac: a title pipeline as a Metal pipeline (`VICTORY_GPU=metal`).
//!
//! The same stages and root signature as the D3D12 path (`super::layout`);
//! each stage's part of the root signature goes into that stage's DXIL
//! container, and Apple's shader converter turns the containers into Metal
//! programs (`crate::metal`). The render state becomes Metal's: target
//! formats and blending in the pipeline, depth and stencil in a state of
//! their own, and the rasterizer state the recorder sets with each draw.
//!
//! Rectangle lists take the geometry shader the D3D12 path gives them
//! (`victory_shader::emit::rectangle_gs`), run through the converter's
//! geometry emulation: the vertex shader as an object program, the geometry
//! shader as a mesh program. Quads are drawn as triangle lists, as on the
//! D3D12 path.
//!
//! Input layouts are Metal's vertex fetch (`metal-bridge.sh`): each element
//! by its semantic, the title's slot at buffer 6 + slot, strides with each
//! draw's buffers. Not yet: input layouts in rectangle lists; such
//! pipelines are refused and counted ([`refused`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::emit::Culled;
use victory_shader::emit::root::{Visibility, with_root_signature};
use windows::Win32::Graphics::Direct3D12::*;

use super::Shader;
use super::host::{GraphicsState, QUADS, RECTANGLES, host_blend};
use crate::mac_switches::Bounds;
use super::layout::{Layout, layout};
use crate::metal::format::{self, mtl};
use crate::metal::stream::GeometrySizes;
use crate::metal::{DepthArgs, Handle, Program, RenderTargets, VertexInput, blend_word};

mod listed_alpha;

/// What a draw sets besides the pipeline: `MTLCullMode`, `MTLWinding`,
/// `MTLTriangleFillMode`, depth bias, slope and clamp, `MTLDepthClipMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Raster {
    pub(crate) cull: u64,
    pub(crate) winding: u64,
    pub(crate) fill: u64,
    pub(crate) bias: [f32; 3],
    pub(crate) clip: u64,
    /// mac (`VICTORY_WIRE_OVERLAY`): opaque scene geometry the title draws with conservative
    /// rasterization ([`scene_wire`]): overhead wires and the like, drawn over the upscaled picture.
    pub(crate) scene_wire: bool,
    /// mac (`VICTORY_METAL_SMALL_PASSES`): what its programs are in the list of short passes
    /// (`crate::list::metal::small_passes::of`; 0: not in it), and the first target's blend word.
    pub(crate) small: u8,
    pub(crate) blend: u64,
}

/// A title pipeline on Metal.
pub(crate) struct MetalPipeline {
    pub(crate) compute: bool,
    pub(crate) mesh: bool,
    pub(crate) wire: Option<WireOverlay>,
    /// The compute or render pipeline.
    pub(crate) handle: Handle,
    /// A compute program's or a mesh program's thread-group size.
    pub(crate) threads: [u64; 3],
    /// The depth-stencil state (0: none, for compute).
    pub(crate) depth: Handle,
    pub(crate) raster: Raster,
    /// Where each stage's bindings are (the stages in `stages`' order).
    pub(crate) layout: Layout,
    pub(crate) stages: Vec<(Arc<Shader>, Visibility)>,
    /// A pipeline with a geometry program: its draw sizes. Its vertex
    /// program's arguments go to the object stage.
    pub(crate) geometry: Option<GeometrySizes>,
    /// `VICTORY_METAL_CONSERVATIVE_GRID`: the geometry program stands in for
    /// conservative rasterization and culls by itself. The same pipeline
    /// without it, for draws that are no triangle lists (0: another pipeline).
    pub(crate) grid_plain: Handle,
    /// mac (`VICTORY_METAL_RECT_VERTEX=1`): beside a geometry program's, the
    /// pipeline whose vertex program completes the rectangles itself, for
    /// draws of twice the vertices that are not indexed. The same arguments,
    /// to the vertex stage.
    pub(crate) rect_vertex: Option<Handle>,
    /// The title's vertex buffer slots its input layout reads (bit per slot).
    pub(crate) vertex_slots: u32,
    /// Per-vertex input elements `(slot, byte_offset, dxgi_format)` when this
    /// is a rectangle-list pipeline with an input layout (expanded to triangles
    /// by `crate::primitive::expand_rects` on `DrawInstanced`).
    pub(crate) rect_inputs: Vec<(u32, u32, u32)>,
    /// Per-stage GPU address of its static samplers' table (in `stages` order,
    /// matching `layout.root.for_stage(v).samplers`), which the converter reads
    /// after that stage's root arguments (0: none).
    pub(crate) static_samplers: Vec<u64>,
    /// A compute program every dispatch of which a barrier follows
    /// (`crate::mac_switches::barrier_after`).
    pub(crate) barrier_after: bool,
    /// mac (`VICTORY_ARGS_PLAN`): what binding each stage takes (in `stages`' order), each worked out at
    /// its first draw or dispatch.
    pub(crate) plans: Vec<std::sync::OnceLock<crate::list::metal::plan::StagePlan>>,
}

/// mac (`VICTORY_WIRE_OVERLAY`): a wire pipeline's variant with the library's coverage fragment program
/// in place of the title's pixel program (`crate::metal::wire_overlay`'s two targets, no depth), made with
/// the pipeline, not at the first wire. Its draws are drawn again in the title's own list.
pub(crate) struct WireOverlay {
    pub(crate) handle: Handle,
}

impl Drop for WireOverlay {
    // Command buffers in flight may still use it: released frames on, as a pipeline's own.
    fn drop(&mut self) {
        crate::metal::memory::bury(self.handle);
    }
}

/// Stencil operations a second draw of the same geometry repeats harmlessly: keep, zero, replace.
fn replay_safe_stencil(f: &D3D12_DEPTH_STENCILOP_DESC) -> bool {
    [f.StencilFailOp, f.StencilDepthFailOp, f.StencilPassOp].iter().all(|op| matches!(op.0, 1..=3))
}

/// mac (`VICTORY_WIRE_OVERLAY`; the rule is WinMac's, 0e60f97): whether a pipeline draws opaque scene
/// geometry with conservative rasterization: at least three colour targets and a depth target, no
/// blending, and stencil off or only replay-safe ([`replay_safe_stencil`]). Apple GPUs have no
/// conservative rasterization, so a wire thinner than a pixel of the render size loses most of its
/// pixels there.
fn scene_wire(g: &GraphicsState, blend: &D3D12_BLEND_DESC, stencil_on: bool) -> bool {
    let independent = blend.IndependentBlendEnable.as_bool();
    let d = &g.depth;
    g.rasterizer.ConservativeRaster.0 != 0
        && !blend.AlphaToCoverageEnable.as_bool()
        && g.targets.NumRenderTargets >= 3
        && g.depth_format.0 != 0
        && (!stencil_on || [&d.FrontFace, &d.BackFace].iter().all(|f| replay_safe_stencil(f)))
        && (0..(g.targets.NumRenderTargets as usize).min(8)).all(|i| {
            let b = &blend.RenderTarget[if independent { i } else { 0 }];
            !b.BlendEnable.as_bool() && !b.LogicOpEnable.as_bool()
        })
}

/// mac (`VICTORY_WIRE_OVERLAY`, log only with it): pipelines made that the rule takes for wires, and of
/// them those left out (a program that writes memory or a heap or has root UAVs, an input layout, a
/// geometry program, a merged variant).
static WIRE_PIPELINES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// (taken for wires, of them left out) so far.
pub(crate) fn wire_pipelines() -> [u64; 2] {
    [WIRE_PIPELINES[0].load(Ordering::Relaxed), WIRE_PIPELINES[1].load(Ordering::Relaxed)]
}

/// An input layout as the bridge takes it, its slots, and per-vertex
/// `(slot, byte_offset, dxgi_format)` descriptors for rectangle expansion;
/// `None` for one Metal's vertex fetch cannot read (a format, more than 16
/// elements or slots past 15).
fn vertex_inputs(inputs: &[D3D12_INPUT_ELEMENT_DESC]) -> Option<(Vec<VertexInput>, u32, Vec<(u32, u32, u32)>)> {
    if inputs.len() > 16 {
        return None;
    }
    let mut ends = [0u64; 16];
    let mut slots = 0u32;
    let mut out = Vec::new();
    let mut rect_elems = Vec::new();
    for e in inputs {
        let slot = e.InputSlot as usize;
        if slot >= 16 {
            return None;
        }
        let format = format::vertex(e.Format.0 as u32)?;
        let bytes = crate::resource::element(e.Format.0 as u32)?.0;
        // D3D12_APPEND_ALIGNED_ELEMENT: after the slot's last element.
        let offset = if e.AlignedByteOffset == u32::MAX { ends[slot] } else { u64::from(e.AlignedByteOffset) };
        ends[slot] = offset + bytes;
        // SAFETY: the element's name points into the state's own strings.
        let semantic = unsafe { e.SemanticName.to_string() }.ok()?;
        let name = format!("{}{}", semantic.to_ascii_lowercase(), e.SemanticIndex);
        let instanced = e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
        if !instanced {
            rect_elems.push((slot as u32, offset as u32, e.Format.0 as u32));
        }
        let mut input = VertexInput {
            format,
            offset,
            slot: slot as u64,
            instanced: u64::from(instanced),
            step_rate: u64::from(e.InstanceDataStepRate),
            ..Default::default()
        };
        let n = name.len().min(39);
        input.name[..n].copy_from_slice(&name.as_bytes()[..n]);
        out.push(input);
        slots |= 1 << slot;
    }
    Some((out, slots, rect_elems))
}

impl Drop for MetalPipeline {
    // Lists recorded or running may still use it (command buffers keep no
    // references): released frames on (`metal::memory::bury`).
    fn drop(&mut self) {
        for h in [self.handle, self.depth, self.grid_plain, self.rect_vertex.unwrap_or(0)] {
            if h != 0 {
                crate::metal::memory::bury(h);
            }
        }
    }
}

/// Pipelines made: compute, vertex, mesh, geometry.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// (compute, vertex, mesh, geometry) pipelines made so far.
pub(crate) fn made() -> [u64; 4] {
    MADE.each_ref().map(|r| r.load(Ordering::Relaxed))
}

fn refuse(_why: usize, text: &str, shaders: &[Arc<Shader>]) -> Option<MetalPipeline> {
    tracing::debug!(?shaders, "metal: pipeline refused: {text}");
    None
}

/// `D3D12_BLEND` as `MTLBlendFactor`.
fn blend_factor(b: D3D12_BLEND) -> u64 {
    match b.0 {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 8,
        8 => 9,
        9 => 6,
        10 => 7,
        11 => 10,
        14 => 11,
        15 => 12,
        16 => 15,
        17 => 16,
        18 => 17,
        19 => 18,
        20 => 13,
        21 => 14,
        _ => 1,
    }
}

/// `D3D12_BLEND_OP` as `MTLBlendOperation`.
fn blend_op(o: D3D12_BLEND_OP) -> u64 {
    (o.0 as u64).saturating_sub(1).min(4)
}

/// `D3D12_COMPARISON_FUNC` as `MTLCompareFunction` (0, none, as always).
pub(crate) fn compare(c: D3D12_COMPARISON_FUNC) -> u64 {
    match c.0 {
        1..=8 => c.0 as u64 - 1,
        _ => 7,
    }
}

/// `D3D12_STENCIL_OP` as `MTLStencilOperation`.
fn stencil_op(o: D3D12_STENCIL_OP) -> u64 {
    (o.0 as u64).saturating_sub(1).min(7)
}

/// The D3D12 write mask (red 1, green 2, blue 4, alpha 8) as Metal's
/// (red 8, green 4, blue 2, alpha 1).
fn write_mask(m: u8) -> u64 {
    u64::from(m & 1) << 3 | u64::from(m & 2) << 1 | u64::from(m & 4) >> 1 | u64::from(m & 8) >> 3
}

/// Whether `VICTORY_D16S8_BIAS=1` (off by default).
fn d16s8_bias_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_D16S8_BIAS");
        if on {
            tracing::info!("VICTORY_D16S8_BIAS=1: the depth bias of pipelines for the console's 16-bit depth with stencil is scaled by 256; each is counted in a line, and with no such line after this one there is none and the switch changes nothing");
        }
        on
    })
}

/// Whether the switch makes the constant depth bias of `g` another one.
pub(super) fn bias_scaled(g: &GraphicsState) -> bool {
    g.title_d16_s8 && g.rasterizer.DepthBias != 0 && d16s8_bias_on()
}

/// The constant depth bias of `g` for Metal. With `scale`
/// (`VICTORY_D16S8_BIAS=1`) that of a pipeline for the console's 16-bit depth
/// with stencil is taken 256 times: the title counts it in steps of that
/// format, 1/65535, and on the 32-bit float depth that stands in for it
/// (`crate::resource::pc_format`) it counts in steps of the float, 2^-24
/// where a triangle's farthest depth is from 0.5 to 1, which is 256 times
/// less. Nearer 0 the float's steps are finer still (2^-25 from 0.25 to 0.5,
/// and so on), so there the bias stays smaller than the console's: this is
/// exact only for depths from 0.5 to 1. The slope's part and the clamp are
/// not in steps and stay.
///
/// From larp-macos 5866f17d (GPL-3.0-or-later, its 93c1b0f8,
/// `apply_d16_s8_depth_bias`), where 24-bit depth stands in and the factor is
/// right at every depth.
fn depth_bias(g: &GraphicsState, scale: bool) -> f32 {
    let bias = g.rasterizer.DepthBias as f32;
    if scale && g.title_d16_s8 { bias * 256.0 } else { bias }
}

/// Says how many pipelines had their bias scaled: at the first, and as
/// their number doubles.
fn note_bias_scaled(g: &GraphicsState) {
    static SCALED: AtomicU64 = AtomicU64::new(0);
    if !bias_scaled(g) {
        return;
    }
    let pipelines = SCALED.fetch_add(1, Ordering::Relaxed) + 1;
    if pipelines.is_power_of_two() {
        tracing::info!(pipelines, bias = g.rasterizer.DepthBias, slope = g.rasterizer.SlopeScaledDepthBias, "VICTORY_D16S8_BIAS: the fix is applied: pipelines for 16-bit depth with stencil and a constant bias so far (this one's bias is the title's)");
    }
}

/// The targets, blending, depth state and raster state of `g`.
fn graphics(g: &GraphicsState) -> Result<(RenderTargets, DepthArgs, bool, Raster), &'static str> {
    let mut t = RenderTargets { samples: u64::from(g.samples.Count.max(1)), ..Default::default() };
    let blend = host_blend(&g.blend, &g.targets);
    let independent = blend.IndependentBlendEnable.as_bool();
    for i in 0..(g.targets.NumRenderTargets as usize).min(8) {
        let format = format::pixel(g.targets.RTFormats[i].0 as u32);
        if format == mtl::INVALID && g.targets.RTFormats[i].0 != 0 {
            return Err("a target format Metal has not");
        }
        t.colors[i] = format;
        let b = &blend.RenderTarget[if independent { i } else { 0 }];
        t.blend[i] = blend_word(
            b.BlendEnable.as_bool(),
            [blend_factor(b.SrcBlend), blend_factor(b.DestBlend), blend_op(b.BlendOp)],
            [blend_factor(b.SrcBlendAlpha), blend_factor(b.DestBlendAlpha), blend_op(b.BlendOpAlpha)],
            write_mask(b.RenderTargetWriteMask),
        );
    }
    t.alpha_to_coverage = blend.AlphaToCoverageEnable.as_bool();
    let depth_format = format::pixel(g.depth_format.0 as u32);
    if format::has_depth(depth_format) {
        t.depth = depth_format;
    }
    let stencil_target = format::has_stencil(depth_format);
    if stencil_target {
        t.stencil = depth_format;
    }
    t.topology = match g.topology.0 {
        0..=3 => g.topology.0 as u64,
        QUADS | RECTANGLES => 3,
        _ => return Err("a topology Metal has not"),
    };
    let d = &g.depth;
    let depth_on = d.DepthEnable.as_bool() && t.depth != 0;
    let stencil_on = d.StencilEnable.as_bool() && stencil_target;
    let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
        [stencil_op(f.StencilFailOp), stencil_op(f.StencilDepthFailOp), stencil_op(f.StencilPassOp), compare(f.StencilFunc)]
    };
    let depth = DepthArgs {
        compare: if depth_on { compare(d.DepthFunc) } else { 7 },
        write: u64::from(depth_on && d.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL),
        stencil: u64::from(stencil_on),
        front: face(&d.FrontFace),
        back: face(&d.BackFace),
        read_mask: u64::from(d.StencilReadMask),
        write_mask: u64::from(d.StencilWriteMask),
        ..Default::default()
    };
    let r = &g.rasterizer;
    note_bias_scaled(g);
    let raster = Raster {
        cull: match r.CullMode.0 {
            2 => 1,
            3 => 2,
            _ => 0,
        },
        winding: u64::from(r.FrontCounterClockwise.as_bool()),
        fill: u64::from(r.FillMode == D3D12_FILL_MODE_WIREFRAME),
        bias: [depth_bias(g, d16s8_bias_on()), r.SlopeScaledDepthBias, r.DepthBiasClamp],
        clip: u64::from(!r.DepthClipEnable.as_bool()),
        scene_wire: scene_wire(g, &blend, stencil_on),
        small: 0,
        blend: t.blend[0],
    };
    Ok((t, depth, depth_on || stencil_on, raster))
}

/// A converter or driver that rejects the optimized compute pipeline may
/// still accept the ordinary one. Keep the same guarded shader, bindings
/// and thread group on retry. The bridge keys the two variants separately.
fn make_compute<T>(
    bounds: Bounds,
    mut compile: impl FnMut(bool) -> Result<T, String>,
) -> Result<(T, Bounds), String> {
    if bounds == Bounds::Unchecked {
        match compile(true) {
            Ok(p) => return Ok((p, bounds)),
            Err(error) => tracing::warn!(%error, "Metal rejected the optimized compute pipeline, retrying with bounds checks"),
        }
        return compile(false).map(|p| (p, Bounds::Checked));
    }
    compile(false).map(|p| (p, bounds))
}

impl MetalPipeline {
    /// A Metal pipeline for one compute shader, or vertex (or mesh) and
    /// pixel shaders with the graphics state `g`; `None` (said once per
    /// reason, counted in [`refused`]) when it cannot be made.
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>) -> Option<MetalPipeline> {
        Self::build(shaders, g, None)
    }

    /// `VICTORY_MERGE_DRAWS`: a mesh pipeline's variant for merged runs of
    /// draws (`super::translate_merged`); `None` for other pipelines.
    pub(crate) fn new_merged(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, base: &MetalPipeline) -> Option<MetalPipeline> {
        Self::build(shaders, g, Some(&base.raster))
    }

    fn build(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, merged_base: Option<&Raster>) -> Option<MetalPipeline> {
        let merged = merged_base.is_some();
        let m = crate::metal::metal()?;
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none() && shaders.iter().any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh")) {
            return refuse(2, "only vertex, mesh, pixel and compute stages are translated", shaders);
        }
        let mesh = find("mesh");
        let mut stages: Vec<(Arc<Shader>, Visibility)> = if let Some(cs) = compute {
            vec![(cs.clone(), Visibility::All)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms.clone(), Visibility::Mesh),
                (None, Some(vs)) => (vs.clone(), Visibility::Vertex),
                (None, None) => return refuse(2, "no vertex or mesh shader", shaders),
            };
            let mut v = vec![first];
            v.extend(find("pixel").map(|ps| (ps.clone(), Visibility::Pixel)));
            v
        };
        if stages.iter().any(|(s, _)| s.translated().is_none()) {
            return refuse(3, "a stage not translated", shaders);
        }
        if merged {
            let (ms, ps) = super::translate_merged(mesh?, find("pixel").map(Arc::as_ref))?;
            stages = vec![(ms, Visibility::Mesh)];
            stages.extend(ps.map(|ps| (ps, Visibility::Pixel)));
        } else
        // Mesh outputs over Metal's 32 KiB: translated again together with
        // the pixel shader, as the D3D12 path does.
        if let Some(ms) = mesh.filter(|_| super::link_mesh_outputs())
            && let Some(bytes) = victory_shader::emit::mesh_outputs(&ms.translated()?.host.dxil).map(|o| o.bytes())
            && bytes > super::link_mesh_over()
        {
            // (Of a pixel stage of ours the mesh program knows nothing: it is
            // linked as in the title's pipeline, which has none.)
            let (ours, title) = (find("pixel").filter(|p| p.is_coverage()), find("pixel").filter(|p| !p.is_coverage()));
            let pixel = title.map(Arc::as_ref);
            if let Some((ms, ps)) = super::translate_linked(ms, pixel) {
                stages = vec![(ms, Visibility::Mesh)];
                stages.extend(ps.or_else(|| ours.cloned()).map(|ps| (ps, Visibility::Pixel)));
            } else if ours.is_some() || pixel.is_some_and(|ps| ps.options.is_some_and(|o| o.lod_mask)) {
                // prepare_lod runs after the regular draw is ready. Keep
                // that draw if linking the optional coverage variant fails.
                return None;
            }
        }
        let host: Vec<(&victory_shader::emit::HostShader, Visibility)> =
            stages.iter().map(|(s, v)| Some((&s.translated()?.host, *v))).collect::<Option<_>>()?;
        let layout = layout(&host, compute.is_some(), true);
        let stage_samplers = |v: Visibility| {
            let s = layout.root.for_stage(v).samplers;
            if s.is_empty() { 0 } else { crate::descriptor::metal::static_sampler_table(&s).unwrap_or(0) }
        };
        let container = |shader: &victory_shader::emit::HostShader, v: Visibility| {
            with_root_signature(&shader.dxil, &layout.root.for_stage(v).serialize())
        };
        if compute.is_some() {
            let c = match container(host[0].0, Visibility::All) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: a translated container would not take its root signature");
                    return refuse(2, "container", shaders);
                }
            };
            let compute_samplers = vec![stage_samplers(Visibility::All)];
            let bounds = compute.map_or(Bounds::Checked, |cs| crate::mac_switches::bounds_of(&cs.hash));
            let made = make_compute(bounds, |unchecked| {
                if unchecked { m.compute_pipeline_unchecked(&c) } else { m.compute_pipeline(&c) }
            });
            if let (Ok((p, actual)), Some(cs)) = (&made, compute) {
                note_compute(&cs.hash, p.handle, &c, p.threads);
                no_bounds(m, &cs.hash, p.handle, &c, *actual);
                // mac (`VICTORY_METAL_SKIP_DISPATCH`): the bridge runs none of its dispatches.
                if crate::mac_switches::skip_dispatch(&cs.hash) {
                    m.skip_dispatches(p.handle);
                }
                if crate::mac_switches::meshlet_cull(&cs.hash) {
                    m.meshlet_cull(p.handle);
                }
                let stops = crate::mac_switches::tour_stops(&cs.hash);
                if stops != 0 {
                    m.leave_out(p.handle, stops);
                }
                second_half(m, cs, p, &layout, *actual);
                if stops == 0 && compute_samplers.first().is_some_and(|&table| table != 0) {
                    super::shadow_pairs::made(m, cs, p.handle);
                }
            }
            return match made {
                Ok((p, _)) => Some(count_made(0, MetalPipeline {
                    compute: true,
                    mesh: false,
                    wire: None,
                    handle: p.handle,
                    threads: p.threads,
                    depth: 0,
                    raster: Raster::default(),
                    layout,
                    plans: crate::list::metal::plan::unplanned(stages.len()),
                    stages,
                    geometry: None,
                    grid_plain: 0,
                    rect_vertex: None,
                    vertex_slots: 0,
                    rect_inputs: Vec::new(),
                    static_samplers: compute_samplers,
                    barrier_after: crate::mac_switches::barrier_after(&shaders[0].hash),
                })),
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: compute pipeline refused");
                    refuse(2, "compute pipeline", shaders)
                }
            };
        }
        let Some(g) = g else {
            return refuse(2, "a graphics pipeline without its state", shaders);
        };
        let Some((inputs, vertex_slots, rect_elems)) = vertex_inputs(&g.inputs) else {
            return refuse(0, "an input layout Metal's vertex fetch cannot read", shaders);
        };
        let rect_inputs = if !inputs.is_empty() && g.topology.0 == RECTANGLES { rect_elems } else { Vec::new() };
        // Rectangle lists without input layouts: the geometry shader that adds
        // each rectangle's fourth corner, as on the D3D12 path (which refuses
        // those whose pixel shader reads non-provoking vertex values too).
        // Rectangle lists with input layouts run as plain vertex pipelines and
        // expand rectangles into triangles at submission (`primitive::expand_rects`).
        let geometry = if inputs.is_empty() && g.topology.0 == RECTANGLES {
            if stages[0].1 != Visibility::Vertex {
                return refuse(1, "a rectangle list without a vertex shader", shaders);
            }
            if host.get(1).is_some_and(|(ps, _)| victory_shader::emit::needs_vertex_deltas(&ps.dxil)) {
                return refuse(1, "non-provoking vertex values in a rectangle list", shaders);
            }
            match victory_shader::emit::rectangle_gs(&host[0].0.dxil) {
                Ok(gs) => Some(gs),
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: no rectangle geometry shader");
                    return refuse(1, "no rectangle geometry shader", shaders);
                }
            }
        } else {
            None
        };
        let (mut targets, depth_args, depth_used, mut raster) = match graphics(g) {
            Ok(t) => t,
            Err(why) => return refuse(2, why, shaders),
        };
        let containers: Option<Vec<Vec<u8>>> = host.iter().map(|&(s, v)| container(s, v).ok()).collect();
        let Some(containers) = containers else {
            return refuse(2, "container", shaders);
        };
        let is_mesh = stages[0].1 == Visibility::Mesh;
        let fragment = (containers.len() > 1).then(|| containers[1].as_slice());
        // VICTORY_METAL_CONSERVATIVE_GRID: made first, with the geometry
        // program that reaches every cell a volume touches; where that is
        // refused the draws stay as they were.
        let grid = super::conservative_grid().filter(|_| {
            geometry.is_none()
                && inputs.is_empty()
                && stages[0].1 == Visibility::Vertex
                && volume_draw(&g.rasterizer, &targets)
                && host.get(1).is_some_and(|(ps, _)| victory_shader::emit::only_flat_inputs(&ps.dxil))
        });
        let grid = grid.and_then(|size| {
            let culled = match raster.cull {
                1 => Culled::Front,
                2 => Culled::Back,
                _ => Culled::None,
            };
            victory_shader::emit::conservative_gs(&host[0].0.dxil, culled, raster.winding == 1, size)
                .map_err(|e| e.to_string())
                .and_then(|gs| m.render_pipeline(Program::Geometry { vertex: &containers[0], geometry: &gs }, fragment, &targets, &inputs))
                .inspect(|_| tracing::info!(?shaders, cull = raster.cull, cells = ?size, "VICTORY_METAL_CONSERVATIVE_GRID: draws into every cell its volumes touch"))
                .inspect_err(|e| tracing::warn!(error = %e, ?shaders, "VICTORY_METAL_CONSERVATIVE_GRID: refused; drawn as without it"))
                .ok()
        });
        let first = match &geometry {
            Some(gs) => Program::Geometry { vertex: &containers[0], geometry: gs },
            None if is_mesh => Program::Mesh(&containers[0]),
            None => Program::Vertex(&containers[0]),
        };
        // A converter may accept the missing secondary output or refuse
        // it on every draw. Resolve the one verified mismatch before
        // conversion, including hits in the IR cache.
        if grid.is_none() {
            listed_alpha::resolve(shaders, g, &mut targets, &mut raster, fragment, merged_base)?;
        }
        // The system's shader compiler can drop its connection under load
        // (XPC_ERROR_CONNECTION_INTERRUPTED, seen while merged-draw variants
        // are made beside the pipelines): such a pipeline is tried again, three
        // times at most. A few merged variants crash the compiler every time;
        // those are refused, and their runs are drawn one by one.
        let mut tries = 0u64;
        let pipeline = loop {
            match m.render_pipeline(first, fragment, &targets, &inputs) {
                Ok(p) => break p,
                Err(e) if tries < 3 && e.contains("XPC_ERROR") => {
                    tries += 1;
                    tracing::info!(error = %e, tries, ?shaders, "metal: render pipeline compile interrupted; trying again");
                    std::thread::sleep(std::time::Duration::from_millis(250 * tries));
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e, key = %super::make::key(shaders, Some(g)), ?shaders, merged,
                        coverage = shaders.iter().any(|s| s.is_coverage() || s.options.is_some_and(|o| o.lod_mask)),
                        "metal: render pipeline refused"
                    );
                    if let Some(p) = grid {
                        m.release(p.handle);
                    }
                    return refuse(2, "render pipeline", shaders);
                }
            }
        };
        let rect_vertex = (geometry.is_some() && crate::mac_switches::rect_vertex())
            .then(|| {
                let made = || -> Result<Option<Handle>, String> {
                    let Some(vs) = stages[0].0.translate_rectangles()? else { return Ok(None) };
                    if !binds_alike(&vs, host[0].0) {
                        return Err("it does not bind as the first".into());
                    }
                    let vs = container(&vs, host[0].1).map_err(|e| e.to_string())?;
                    m.render_pipeline(Program::Vertex(&vs), fragment, &targets, &[]).map(|p| Some(p.handle))
                };
                let made = made();
                let why = match &made {
                    Ok(Some(_)) => "made",
                    Ok(None) => "not a program for it",
                    Err(e) => e,
                };
                tracing::info!(?shaders, why, "VICTORY_METAL_RECT_VERTEX: a vertex program for its rectangles");
                made.ok().flatten()
            })
            .flatten();
        // The grid's pipeline takes the plain one's place, which stays for
        // draws that are no triangle lists.
        let (pipeline, geometry, grid_plain) = match grid {
            Some(p) => (p, Some(p.threads), pipeline.handle),
            None => (pipeline, geometry.map(|_| pipeline.threads), 0),
        };
        note_graphics(shaders, pipeline.handle, if geometry.is_some() { "geometry" } else if is_mesh { "mesh" } else { "vertex" }, merged);
        let stops = shaders.iter().fold(0, |all, s| all | crate::mac_switches::tour_stops(&s.hash));
        if stops != 0 {
            for p in [pipeline.handle, grid_plain, rect_vertex.unwrap_or(0)] {
                if p != 0 {
                    m.leave_out(p, stops);
                }
            }
        }
        let depth = if depth_used { m.depth_state(depth_args).unwrap_or(0) } else { 0 };
        let static_samplers = stages.iter().map(|&(_, v)| stage_samplers(v)).collect();
        // mac (`VICTORY_WIRE_OVERLAY`): a wire pipeline with no input layout and no geometry program, whose
        // programs write no memory, heap or root UAV (counters are not scene geometry), and that is no merged
        // variant, gets its overlay variant here. Counted either way while the switch is on.
        if inputs.is_empty() && geometry.is_none() && !merged && stops == 0
            && let (Some(ps), Some(vs), None) = (find("pixel"), find("vertex"), mesh) {
            raster.small = crate::list::metal::small_passes::of(&ps.hash, &vs.hash);
            crate::list::metal::small_passes::prepare(raster.small);
        }
        let mut wire = None;
        if raster.scene_wire && crate::metal::wire_overlay::on() {
            let writes = stages.iter().any(|(s, _)| s.translated().is_none_or(|t| t.host.memory_writes || t.host.heap_writes || !t.host.root_uavs.is_empty()));
            WIRE_PIPELINES[0].fetch_add(1, Ordering::Relaxed);
            let left_out = writes || !inputs.is_empty() || geometry.is_some() || merged;
            let mut why = if left_out { "left out" } else { "kept" };
            if !left_out {
                let started = std::time::Instant::now();
                match m.wire_overlay_pipeline(&containers[0], is_mesh, targets.topology) {
                    Ok(handle) => {
                        note_graphics(shaders, handle, "wires' coverage over the upscale", merged);
                        tracing::info!(?shaders, mesh = is_mesh, build_ms = started.elapsed().as_millis() as u64, "VICTORY_WIRE_OVERLAY: overlay pipeline made");
                        wire = Some(WireOverlay { handle });
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, ?shaders, "VICTORY_WIRE_OVERLAY: overlay pipeline refused");
                        why = "its overlay pipeline was refused";
                    }
                }
            }
            if wire.is_none() {
                WIRE_PIPELINES[1].fetch_add(1, Ordering::Relaxed);
            }
            tracing::info!(?shaders, why, writes, inputs = inputs.len(), "VICTORY_WIRE_OVERLAY: a pipeline of conservative rasterization over the scene's targets");
        }
        raster.scene_wire = wire.is_some();
        Some(count_made(if geometry.is_some() { 3 } else if is_mesh { 2 } else { 1 }, MetalPipeline {
            compute: false,
            mesh: is_mesh,
            wire,
            handle: pipeline.handle,
            threads: pipeline.threads,
            depth,
            raster,
            layout,
            plans: crate::list::metal::plan::unplanned(stages.len()),
            stages,
            geometry,
            grid_plain,
            rect_vertex,
            vertex_slots,
            rect_inputs,
            static_samplers,
            barrier_after: false,
        }))
    }
}

/// `VICTORY_METAL_MESH_PULL` (`super::mesh_pull`): a mesh pipeline's pull
/// variant. Its mesh draws run as `compute` before their pass, which writes
/// each thread's vertex and its primitive's indices to the bridge's scratch
/// ring, and as an indexed draw of `render` in the pass.
pub(crate) struct PullPipeline {
    /// The mesh program as a compute pipeline, with its own layout (one
    /// stage, visible to all; its arguments are made from the graphics
    /// roots, as the mesh stage's are).
    pub(crate) compute: Arc<MetalPipeline>,
    /// The vertex program that reads the ring (its one root argument, the
    /// ring's address, is the bridge's to bind) with the title pipeline's
    /// pixel program (its container and arguments unchanged) and targets.
    pub(crate) render: Handle,
    /// Where the compute program's root arguments hold the address of the
    /// draw's record and of the scratch ring (bytes in), which the bridge
    /// writes.
    pub(crate) record_at: u64,
    pub(crate) ring_at: u64,
    /// The bytes of a vertex in the ring.
    pub(crate) stride: u64,
    /// `VICTORY_METAL_PULL_MERGE` (`super::pull_merge`): the compute form
    /// for a run of draws; `None` with the switch off, or where it is
    /// refused or does not bind just as `compute` (draws then run one by
    /// one, as without).
    pub(crate) merged: Option<MetalPipeline>,
    /// Where `compute`'s root arguments hold the draw's user data (bytes
    /// in, dwords): all that may differ between the draws of a run.
    pub(crate) user: (u64, u64),
    /// `VICTORY_METAL_CONSERVATIVE` (`super::conservative`): `render`'s vertex
    /// program is the one of conservative draws, which draws without indices
    /// and takes more arguments (`victory_shader::emit::touched_root`).
    pub(crate) touched: bool,
    /// Only in an explicit A/B comparison. All stages and the ring
    /// stride must be selected from the same variant for a draw.
    pub(crate) lean: Option<Box<PullPipeline>>,
}

/// Whether a pipeline with rasterizer state `r` and targets `t` sorts volumes
/// into a grid (`VICTORY_METAL_CONSERVATIVE_GRID`): conservative triangles
/// without a target, whose pixel program does all there is to do.
fn volume_draw(r: &D3D12_RASTERIZER_DESC, t: &RenderTargets) -> bool {
    r.ConservativeRaster == D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON
        && r.FillMode != D3D12_FILL_MODE_WIREFRAME
        && t.topology == 3
        && t.colors.iter().all(|&c| c == 0)
        && (t.depth, t.stencil) == (0, 0)
}

/// Whether `g`'s rasterizer state asks for conservative rasterization.
fn asks_conservative(g: &GraphicsState) -> bool {
    g.rasterizer.ConservativeRaster == D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON
}

/// `VICTORY_METAL_CONSERVATIVE`: whether the pulled draws of the mesh pipeline
/// of `shaders` and `g` are to cover every pixel their triangles touch.
fn wants_conservative(shaders: &[Arc<Shader>], g: &GraphicsState) -> bool {
    let level = super::conservative();
    if level == 0 {
        return false;
    }
    let targets = &g.targets.RTFormats[..(g.targets.NumRenderTargets as usize).min(8)];
    let scene = g.depth_format.0 != 0 && targets.iter().any(|f| f.0 != 0);
    let named = shaders.iter().any(|s| s.stage == "mesh" && super::conservative_programs().contains(&s.hash));
    named || (asks_conservative(g) && (level >= 2 || scene))
}

/// `VICTORY_METAL_CONSERVATIVE`: a line for a pipeline just made that asks for
/// conservative rasterization or is drawn so.
pub(crate) fn note_conservative(shaders: &[Arc<Shader>], g: &GraphicsState, pull: Option<&PullPipeline>) {
    if super::conservative() == 0 {
        return;
    }
    let (asks, touched) = (asks_conservative(g), pull.is_some_and(|p| p.touched));
    if !asks && !touched {
        return;
    }
    let targets: Vec<i32> = g.targets.RTFormats[..(g.targets.NumRenderTargets as usize).min(8)].iter().map(|f| f.0).collect();
    tracing::info!(
        ?shaders,
        asks,
        covers = if touched { "every pixel touched" } else { "pixels by their centres" },
        ?targets,
        depth = g.depth_format.0,
        cull = g.rasterizer.CullMode.0,
        "metal: conservative rasterization"
    );
}

impl Drop for PullPipeline {
    fn drop(&mut self) {
        if self.render != 0 {
            crate::metal::memory::bury(self.render);
        }
    }
}

/// Pull variants made and refused (by the compute pipeline, the render
/// pipeline).
static PULL_MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `VICTORY_METAL_PULL_LEAN`: pull variants with a lean form, those whose
/// pixel program reads every channel (none needed), lean forms refused, the
/// different lean forms translated, and of the variants with one the bytes
/// of a vertex before and after, summed.
static LEAN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// `VICTORY_METAL_PULL_LEAN=f16`: lean forms made without it, as the form
/// with it was not translated (after `LEAN_BYTES`' two), and those made
/// with it, which hold a 16-bit element as its 16 bits.
const LEAN_F16_WIDE: usize = 6;
const LEAN_F16_PACKED: usize = 7;
const LEAN_MADE: usize = 0;
const LEAN_WHOLE: usize = 1;
const LEAN_REFUSED: usize = 2;
const LEAN_FORMS: usize = 3;
const LEAN_BYTES: usize = 4;

/// A lean form was translated for the first time (`super::translate_pull`).
pub(crate) fn lean_form_made() {
    LEAN[LEAN_FORMS].fetch_add(1, Ordering::Relaxed);
}

/// `VICTORY_METAL_PULL_LEAN`: the counts so far as the line says them.
pub(crate) fn lean_text() -> String {
    let n = LEAN.each_ref().map(|r| r.load(Ordering::Relaxed));
    let per = |bytes: u64| if n[LEAN_MADE] == 0 { 0.0 } else { bytes as f64 / n[LEAN_MADE] as f64 };
    // (`f16`: named only where a form was left without it.)
    let wide = if n[LEAN_F16_WIDE] + n[LEAN_F16_PACKED] == 0 {
        String::new()
    } else {
        format!(", lean forms with 16-bit elements packed {}, left without f16 {}", n[LEAN_F16_PACKED], n[LEAN_F16_WIDE])
    };
    format!(
        "pull variants with a lean form {} ({} different forms; a vertex {:.1} bytes, {:.1} before), with every channel read {}, lean forms refused {}{wide}",
        n[LEAN_MADE],
        n[LEAN_FORMS],
        per(n[LEAN_BYTES + 1]),
        per(n[LEAN_BYTES]),
        n[LEAN_WHOLE],
        n[LEAN_REFUSED]
    )
}

/// `VICTORY_METAL_MESH_PULL`: (made, compute pipeline refused, render
/// pipeline refused) pull variants so far.
pub(crate) fn pull_made() -> [u64; 3] {
    PULL_MADE.each_ref().map(|r| r.load(Ordering::Relaxed))
}

/// Mesh pipelines left without a pull variant, by reason (log only):
/// geometry emulation, a linked pair, then the mesh program's outputs as
/// `victory_shader`'s `pull_refused` reads them (per-primitive outputs, no
/// position, a clip distance, another system value), and the rest (no
/// translation, no record or ring, a root signature not taken). Pipelines
/// the bridge refused are in [`PULL_MADE`].
static PULL_NONE: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const NONE_GEOMETRY: usize = 0;
const NONE_LINKED: usize = 1;
const NONE_PRIMITIVE: usize = 2;
const NONE_NO_POSITION: usize = 3;
const NONE_CLIP: usize = 4;
const NONE_SYSTEM: usize = 5;
const NONE_OTHER: usize = 6;

/// `VICTORY_METAL_MESH_PULL`: mesh pipelines without a pull variant so far,
/// by reason ([`PULL_NONE`]).
pub(crate) fn pull_none() -> [u64; 7] {
    PULL_NONE.each_ref().map(|r| r.load(Ordering::Relaxed))
}

/// Why the mesh program in translated container `dxil` has no compute form
/// (a `NONE_*`), by the rules and in the order of `victory_shader`'s
/// `pull_refused`, read from the container's own signature parts (`OSG1`,
/// `PSG1`: the element count, the elements' offset, then 32 bytes an
/// element, its system value at 12 as a D3D_NAME and its register at 20,
/// all ones for none). Log only: `victory_shader::emit::mesh_pullable`
/// decides.
fn pull_reason(dxil: &[u8]) -> usize {
    use victory_shader::{Container, FourCC};
    let Ok(c) = Container::parse(dxil) else { return NONE_OTHER };
    let elements = |fourcc: FourCC| -> Vec<(u32, u32)> {
        let Some(part) = c.part(fourcc) else { return Vec::new() };
        let word = |at: usize| part.data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let (Some(n), Some(first)) = (word(0), word(4)) else { return Vec::new() };
        (0..n as usize).filter_map(|i| Some((word(first as usize + 32 * i + 12)?, word(first as usize + 32 * i + 20)?))).collect()
    };
    let (outputs, prims) = (elements(FourCC::OSG1), elements(FourCC::PSG1));
    // D3D_NAME: 0 none, 1 position, 2 clip distance.
    if !prims.is_empty() {
        NONE_PRIMITIVE
    } else if !outputs.iter().any(|&(name, register)| name == 1 && register != u32::MAX) {
        NONE_NO_POSITION
    } else if outputs.iter().any(|&(name, _)| name == 2) {
        NONE_CLIP
    } else if outputs.iter().any(|&(name, _)| !matches!(name, 0 | 1)) {
        NONE_SYSTEM
    } else {
        NONE_OTHER
    }
}

/// Whether two translated programs bind the same: root arguments made for
/// one are the other's.
fn binds_alike(a: &victory_shader::emit::HostShader, b: &victory_shader::emit::HostShader) -> bool {
    a.user_data == b.user_data
        && a.samplers == b.samplers
        && a.static_samplers == b.static_samplers
        && a.root_cbvs == b.root_cbvs
        && a.root_srvs == b.root_srvs
        && a.root_uavs == b.root_uavs
        && a.root_srv_bytes == b.root_srv_bytes
        && (a.memory, a.memory_writes, a.view_addresses, a.heap, a.heap_writes, a.view_marks)
            == (b.memory, b.memory_writes, b.view_addresses, b.heap, b.heap_writes, b.view_marks)
}

/// `VICTORY_METAL_MESH_PULL_MORE=linked`: the pixel shader of `shaders` (the
/// title's own, translated on its own; `Some(None)` for a pipeline without
/// one) where it can take the place of the linked pair's in the pull variant
/// of `base`; `None` where it cannot.
///
/// A pair is linked only to bring the mesh program's outputs under Metal's
/// limit on a mesh stage's outputs: the mesh program keeps the outputs the
/// pixel program reads, and both declare them in the pair's own shape. A
/// pull variant has no mesh stage: its vertex program declares the title's
/// mesh outputs as they are (`victory_shader::emit::Options::mesh_pull`),
/// which is what the title's own pixel program reads. The draw binds the
/// pixel stage as the pipeline's pixel program has it, so the stand-in must
/// bind alike: the same layout from the title's two programs as the pair
/// gave, and the same bindings in the pixel program itself.
fn unlinked_pixel<'a>(shaders: &'a [Arc<Shader>], ms: &Arc<Shader>, base: &MetalPipeline) -> Option<Option<&'a Arc<Shader>>> {
    let ps = shaders.iter().find(|s| s.stage == "pixel");
    let theirs = base.stages.iter().find(|(_, v)| *v == Visibility::Pixel).map(|(s, _)| s);
    let mut hosts = vec![(&ms.translated()?.host, Visibility::Mesh)];
    match (ps, theirs) {
        (Some(ps), Some(theirs)) => {
            let own = &ps.translated()?.host;
            if !binds_alike(own, &theirs.translated()?.host) {
                return None;
            }
            hosts.push((own, Visibility::Pixel));
        }
        (None, None) => {}
        _ => return None,
    }
    (layout(&hosts, false, true) == base.layout).then_some(ps)
}

/// Share only while another graphics pipeline still needs this exact
/// compute program. No translation table lock is held during creation.
/// Failure and incomplete static bindings must be retryable.
fn live_compute<T>(
    slot: Option<&std::sync::Mutex<std::sync::Weak<T>>>,
    build: impl FnOnce() -> Option<(T, bool)>,
) -> Option<Arc<T>> {
    let mut slot = slot.map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(hit) = slot.as_deref().and_then(std::sync::Weak::upgrade) {
        return Some(hit);
    }
    let (value, complete) = build()?;
    let made = Arc::new(value);
    if complete && let Some(slot) = slot.as_deref_mut() {
        *slot = Arc::downgrade(&made);
    }
    Some(made)
}

impl PullPipeline {
    /// The pull variant of mesh pipeline `base` (made from `shaders` and
    /// `g`); `None` for a mesh program whose outputs have no compute form
    /// (clip distances without `VICTORY_METAL_MESH_PULL_MORE=clip`), for a
    /// pipeline made of a linked pair (its pixel program reads pruned
    /// outputs) without `VICTORY_METAL_MESH_PULL_MORE=linked`, and where a
    /// pipeline is refused.
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, base: &MetalPipeline) -> Option<PullPipeline> {
        let g = g?;
        if !base.mesh || base.wire.is_some() {
            return None;
        }
        let none = |why: usize| {
            PULL_NONE[why].fetch_add(1, Ordering::Relaxed);
            None
        };
        if base.geometry.is_some() {
            return none(NONE_GEOMETRY);
        }
        let Some(ms) = shaders.iter().find(|s| s.stage == "mesh") else { return none(NONE_OTHER) };
        // A pipeline made of a linked pair: with
        // `VICTORY_METAL_MESH_PULL_MORE=linked` its variant is made of the
        // title's two programs as they are translated each on its own
        // ([`unlinked_pixel`]); without, or where that pixel program cannot
        // stand in, it has none.
        let linked = !base.stages.first().is_some_and(|(s, _)| Arc::ptr_eq(s, ms));
        let own_pixel = if linked {
            match super::pull_more().1.then(|| unlinked_pixel(shaders, ms, base)).flatten() {
                Some(ps) => ps,
                None => return none(NONE_LINKED),
            }
        } else {
            None
        };
        let Some(plain) = super::translate_pull(ms, false, None) else {
            return none(ms.translated().map_or(NONE_OTHER, |t| pull_reason(&t.host.dxil)));
        };
        // The title pipeline's pixel program as that pipeline has it; of a
        // linked pair, the title's own instead, with the pipeline's root
        // signature (the two bind alike: `unlinked_pixel`).
        let pixel = if linked { own_pixel } else { base.stages.iter().find(|(_, v)| *v == Visibility::Pixel).map(|(ps, _)| ps) };
        let conservative = wants_conservative(shaders, g);
        let build = |program: &Arc<super::Pulled>, lean: bool| {
            Self::build_form(shaders, ms, g, base, pixel, program, conservative, lean)
        };
        if lean_allowed(conservative, asks_conservative(g), super::pull_merge())
            && let Some(lean) = lean_form(ms, &plain, pixel)
        {
            if let Some(made) = build(&lean, true) {
                LEAN[LEAN_MADE].fetch_add(1, Ordering::Relaxed);
                LEAN[LEAN_BYTES].fetch_add(u64::from(plain.stride), Ordering::Relaxed);
                LEAN[LEAN_BYTES + 1].fetch_add(made.stride, Ordering::Relaxed);
                if !super::pull_lean_halves() {
                    return Some(made);
                }
                let mut both = build(&plain, false)?;
                both.lean = Some(Box::new(made));
                return Some(both);
            }
            LEAN[LEAN_REFUSED].fetch_add(1, Ordering::Relaxed);
            tracing::info!(mesh = %ms.hash, "lean pipeline refused, retrying the full vertex layout");
        }
        build(&plain, false)
    }

    /// Make one complete draw variant. Refused optimized compute or render
    /// pipelines fall back together. A title shader always keeps bounds checks.
    fn build_form(
        shaders: &[Arc<Shader>],
        ms: &Arc<Shader>,
        g: &GraphicsState,
        base: &MetalPipeline,
        pixel: Option<&Arc<Shader>>,
        pulled: &Arc<super::Pulled>,
        conservative: bool,
        lean: bool,
    ) -> Option<PullPipeline> {
        let m = crate::metal::metal()?;
        let none = |why: usize| {
            PULL_NONE[why].fetch_add(1, Ordering::Relaxed);
            None
        };
        let pull = pulled.compute.clone();
        let host = &pull.translated()?.host;
        let layout = layout(&[(host, Visibility::All)], true, true);
        let (mut off, mut record_at, mut ring_at, mut user) = (0u64, None, None, (0u64, 0u64));
        for (index, param) in layout.root.params.iter().enumerate() {
            let index = index as u32;
            match param.kind {
                victory_shader::emit::root::ParamKind::Constants { dwords } => {
                    if layout.stages[0].user_data.is_some_and(|(at, _)| at == index) {
                        user = (off, u64::from(dwords));
                    }
                    off += u64::from(dwords) * 4;
                }
                kind => {
                    off = off.next_multiple_of(8);
                    let binding = &layout.stages[0];
                    let slot = |list: &[(u8, u32)]| list.iter().find(|(_, at)| *at == index).map(|(slot, _)| *slot);
                    use victory_shader::emit::root::ParamKind;
                    if matches!(kind, ParamKind::Srv) && slot(&binding.root_srvs) == Some(victory_shader::emit::PULL_RECORD) {
                        record_at = Some(off);
                    }
                    if matches!(kind, ParamKind::Uav) && slot(&binding.root_uavs) == Some(victory_shader::emit::PULL_RING) {
                        ring_at = Some(off);
                    }
                    off += 8;
                }
            }
        }
        let (Some(record_at), Some(ring_at)) = (record_at, ring_at) else {
            tracing::warn!(?shaders, "metal: mesh pull: the compute form binds no record or ring");
            return none(NONE_OTHER);
        };
        static SHARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let share = *SHARE.get_or_init(|| {
            crate::switch::on("VICTORY_METAL_PULL_SHARE") && !super::pull_merge()
                && !crate::switch::on("VICTORY_METAL_MESH_PULL_SORT")
        });
        // An allocated sampler table may still have a missing entry. Keep
        // any translation with static samplers out of this optimization.
        let share = share && layout.root.for_stage(Visibility::All).samplers.is_empty();
        let compute = live_compute(share.then_some(&pulled.plain), || {
            let container = match with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: mesh pull: the compute form would not take its root signature");
                    let _ = none(NONE_OTHER);
                    return None;
                }
            };
            let compute = match m.compute_pipeline(&container) {
                Ok(p) => p,
                Err(e) => {
                    PULL_MADE[1].fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %e, ?shaders, "metal: mesh pull: compute pipeline refused");
                    return None;
                }
            };
            note_compute(&ms.hash, compute.handle, &container, compute.threads);
            let mut complete = true;
            let static_samplers = {
                let s = layout.root.for_stage(Visibility::All).samplers;
                let address = if s.is_empty() { 0 } else { crate::descriptor::metal::static_sampler_table(&s).unwrap_or(0) };
                if !s.is_empty() && address == 0 { complete = false; }
                vec![address]
            };
            if lean && !complete {
                crate::metal::memory::bury(compute.handle);
                return None;
            }
            let compute = MetalPipeline {
                compute: true,
                mesh: false,
                wire: None,
                handle: compute.handle,
                threads: compute.threads,
                depth: 0,
                raster: Raster::default(),
                layout,
                stages: vec![(pull.clone(), Visibility::All)],
                plans: crate::list::metal::plan::unplanned(1),
                geometry: None,
                grid_plain: 0,
                rect_vertex: None,
                vertex_slots: 0,
                rect_inputs: Vec::new(),
                static_samplers,
                barrier_after: false,
            };
            Some((compute, complete))
        })?;
        let merged = if !lean && super::pull_merge() { merged_pull(ms, pulled, &compute, m) } else { None };
        let fragment = match pixel {
            Some(ps) => Some(
                with_root_signature(&ps.translated()?.host.dxil, &base.layout.root.for_stage(Visibility::Pixel).serialize()).ok()?,
            ),
            None => None,
        };
        let (mut targets, ..) = graphics(g).ok()?;
        listed_alpha::inherit(&mut targets, &base.raster, fragment.as_deref())?;
        // Triangles, whatever the mesh pipeline's state names.
        targets.topology = 3;
        let made = |render: Handle, touched: bool, compute: Arc<MetalPipeline>, merged: Option<MetalPipeline>| {
            PULL_MADE[0].fetch_add(1, Ordering::Relaxed);
            note_graphics(shaders, render, if touched { "mesh pull, conservative" } else if lean { "mesh pull, lean" } else { "mesh pull" }, false);
            Some(PullPipeline { compute, render, record_at, ring_at, stride: u64::from(pulled.stride), merged, user, touched, lean: None })
        };
        if conservative {
            // (`fragment` is the program that reads the vertices, of a linked
            // pair the title's own. One whose console code is gone may read
            // where it is in its triangle.)
            let title = pixel.map(|ps| ps.console_container()).filter(|c| !c.is_empty());
            let barycentrics = title.is_none_or(|c| victory_shader::emit::reads_barycentrics(&c));
            let render = victory_shader::emit::touched_vertex(&pulled.vertex, fragment.as_deref(), barycentrics)
                .map_err(|e| e.to_string())
                .and_then(|v| with_root_signature(&v, &victory_shader::emit::touched_root().serialize()))
                .and_then(|v| m.render_pipeline(Program::Vertex(&v), fragment.as_deref(), &targets, &[]));
            match render {
                Ok(p) => return made(p.handle, true, compute, merged),
                Err(e) => tracing::warn!(error = %e, ?shaders, "metal: mesh pull: no conservative variant; its draws cover pixels by their centres"),
            }
        }
        // The vertex program binds the ring alone.
        use victory_shader::emit::root::{Param, ParamKind, RootLayout};
        let ring = Param {
            kind: ParamKind::Srv,
            register: u32::from(victory_shader::emit::PULL_RING),
            space: victory_shader::emit::ROOT_CBV_SPACE,
            visibility: Visibility::Vertex,
        };
        let vertex_root = RootLayout { params: vec![ring], samplers: Vec::new(), flags: RootLayout::flags_for(false) };
        let vertex = match with_root_signature(&pulled.vertex, &vertex_root.serialize()) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "metal: mesh pull: the vertex program would not take its root signature");
                return none(NONE_OTHER);
            }
        };
        let render = match m.render_pipeline(Program::Vertex(&vertex), fragment.as_deref(), &targets, &[]) {
            Ok(p) => p.handle,
            Err(e) => {
                PULL_MADE[2].fetch_add(1, Ordering::Relaxed);
                tracing::info!(error = %e, ?shaders, "metal: mesh pull: render pipeline refused; mesh draws as before");
                return None;
            }
        };
        made(render, false, compute, merged)
    }
}

/// Conservative vertex expansion reads the complete scratch ring.
fn lean_allowed(touched: bool, conservative: bool, merged: bool) -> bool {
    !touched && !conservative && !merged
}

/// `VICTORY_METAL_PULL_LEAN=reads`: the form of mesh program `ms` that writes
/// only what `pixel` reads of its vertex (none: a pipeline without a pixel
/// program), whose plain form is `plain`; `None` with the switch off, where
/// every channel is read (the plain form is the one), and where the lean
/// form is not translated or does not bind as the plain one (it takes the
/// same root arguments, as a run's form does).
fn lean_form(ms: &Shader, plain: &Arc<super::Pulled>, pixel: Option<&Arc<Shader>>) -> Option<Arc<super::Pulled>> {
    if !super::pull_lean_reads() {
        return None;
    }
    let refused = |why: &str| {
        LEAN[LEAN_REFUSED].fetch_add(1, Ordering::Relaxed);
        tracing::info!(mesh = %ms.hash, why, "VICTORY_METAL_PULL_LEAN: no lean form; the plain one runs");
        None
    };
    let reads = match pixel {
        Some(ps) => match ps.translated() {
            Some(t) => Some(t.host.dxil.as_slice()),
            None => return refused("the pixel program is not translated"),
        },
        None => None,
    };
    use victory_shader::emit::PullKept;
    let keep = match victory_shader::emit::pull_keep(&plain.vertex, reads) {
        // (`f16`: with the 16-bit elements as they are, where it has one.)
        PullKept::Lean(keep) => victory_shader::emit::PullKeep {
            half: super::pull_lean_f16() && victory_shader::emit::pull_packs(&ms.console_container(), &keep),
            ..keep
        },
        PullKept::Whole => {
            LEAN[LEAN_WHOLE].fetch_add(1, Ordering::Relaxed);
            return None;
        }
        PullKept::Refused(why) => return refused(why),
    };
    // (`f16`: a form not translated with it is tried without: a program
    // may write the two channels of a dword by different exports.)
    let with_f16 = super::translate_pull(ms, false, Some(keep));
    let lean = match with_f16 {
        Some(lean) => {
            if keep.half {
                LEAN[LEAN_F16_PACKED].fetch_add(1, Ordering::Relaxed);
            }
            Some(lean)
        }
        None if keep.half => {
            let wide = super::translate_pull(ms, false, Some(victory_shader::emit::PullKeep { half: false, ..keep }));
            if wide.is_some() {
                // (Said for the first 16; the line counts them all.)
                if LEAN[LEAN_F16_WIDE].fetch_add(1, Ordering::Relaxed) < 16 {
                    tracing::info!(mesh = %ms.hash, "VICTORY_METAL_PULL_LEAN=f16: the form with 16-bit elements as they are is not translated; the lean form is without it (said for the first 16)");
                }
            }
            wide
        }
        None => None,
    };
    let Some(lean) = lean else {
        return refused("it is not translated");
    };
    let alike = match (lean.compute.translated(), plain.compute.translated()) {
        (Some(a), Some(b)) => binds_alike(&a.host, &b.host),
        _ => false,
    };
    if !alike {
        return refused("it does not bind as the plain form");
    }
    if lean.stride >= plain.stride {
        return refused("its vertex is no shorter");
    }
    Some(lean)
}

/// `VICTORY_METAL_PULL_MERGE`: (merged compute forms made, refused).
static PULL_MERGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// (merged compute forms made, refused) so far.
pub(crate) fn pull_merged_made() -> [u64; 2] {
    PULL_MERGED.each_ref().map(|r| r.load(Ordering::Relaxed))
}

/// The compute pipeline of `pulled`'s compute form, as [`PullPipeline::new`]
/// makes the plain one; `name` is for the log.
fn pull_compute(name: &str, pulled: &super::Pulled, m: &crate::metal::Metal) -> Result<MetalPipeline, String> {
    let host = &pulled.compute.translated().ok_or("not translated")?.host;
    let layout = layout(&[(host, Visibility::All)], true, true);
    let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).map_err(|e| e.to_string())?;
    let p = m.compute_pipeline(&container)?;
    note_compute(name, p.handle, &container, p.threads);
    Ok(MetalPipeline {
        compute: true,
        mesh: false,
        wire: None,
        handle: p.handle,
        threads: p.threads,
        depth: 0,
        raster: Raster::default(),
        layout,
        stages: vec![(pulled.compute.clone(), Visibility::All)],
        plans: crate::list::metal::plan::unplanned(1),
        geometry: None,
        grid_plain: 0,
        rect_vertex: None,
        vertex_slots: 0,
        rect_inputs: Vec::new(),
        static_samplers: vec![0],
        barrier_after: false,
    })
}

/// `VICTORY_METAL_PULL_MERGE`: the compute form for a run of draws of mesh
/// program `ms`, whose plain form is `pulled` and runs as `plain`. It takes
/// the plain one's root arguments, so it is refused unless it binds the
/// same, with the same layout, thread group and vertex in the ring.
fn merged_pull(ms: &Shader, pulled: &super::Pulled, plain: &MetalPipeline, m: &crate::metal::Metal) -> Option<MetalPipeline> {
    let made = || -> Result<MetalPipeline, String> {
        let run = super::translate_pull(ms, true, None).ok_or("not translated")?;
        let alike = match (run.compute.translated(), pulled.compute.translated()) {
            (Some(a), Some(b)) => binds_alike(&a.host, &b.host) && run.stride == pulled.stride,
            _ => false,
        };
        if !alike {
            return Err("it does not bind as the plain form".into());
        }
        let mut made = pull_compute(&format!("{} (runs of draws)", ms.hash), &run, m)?;
        if made.layout != plain.layout || made.threads != plain.threads {
            return Err(format!("another layout or thread group ({:?}, the plain form's {:?})", made.threads, plain.threads));
        }
        made.static_samplers = plain.static_samplers.clone();
        Ok(made)
    };
    match made() {
        Ok(p) => {
            PULL_MERGED[0].fetch_add(1, Ordering::Relaxed);
            Some(p)
        }
        Err(e) => {
            PULL_MERGED[1].fetch_add(1, Ordering::Relaxed);
            tracing::info!(mesh = %ms.hash, error = %e, "VICTORY_METAL_PULL_MERGE: no merged compute form; its draws run one by one");
            None
        }
    }
}

/// `VICTORY_METAL_NOBOUNDS`: for compute program `hash` just made as `plain`
/// from `container`, its second pipeline without bounds checks if the switch
/// lists it, and what the "ab bounds" line needs of the two programs whose
/// encoders it times (the first of the sun shadow chain and of the
/// volumetric light's). Without the switch nothing.
fn no_bounds(m: &crate::metal::Metal, hash: &str, plain: Handle, container: &[u8], bounds: Bounds) {
    let listed = crate::mac_switches::nobounds_count();
    if listed == 0 && !crate::mac_switches::nobounds_all() {
        return;
    }
    match hash {
        "28153514665eb0ad" => m.time_chain(plain, 0),
        "4e65e4280be47b4b" => m.time_chain(plain, 1),
        _ => {}
    }
    if bounds == Bounds::Both {
        match m.without_bounds(container, plain, listed, u64::from_str_radix(hash, 16).unwrap_or(0)) {
            Ok(()) => tracing::info!(hash, plain = format_args!("{plain:#x}"), "VICTORY_METAL_NOBOUNDS: also built without bounds checks"),
            Err(e) => tracing::warn!(hash, error = %e, "VICTORY_METAL_NOBOUNDS: not built without bounds checks; it runs with them"),
        }
    }
}

/// Compute programs by what became of their second translation: by
/// [`crate::mac_switches::SecondMade`], then those built.
static SECOND_MADE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// `VICTORY_METAL_AB=rcp` and `=loops`: for compute program `cs` just made as
/// `plain`, its second pipeline, of its translation with the switch, if that
/// is another program and takes the same arguments; and the programs whose
/// encoders the "ab" line times, as [`no_bounds`] does. Else nothing.
/// (`=bounds_all`: a program with no writes to guard is the same one, built
/// again without bounds checks, unless the first half has it so already.)
fn second_half(m: &crate::metal::Metal, cs: &Shader, plain: &crate::metal::ComputePipeline, layout: &Layout, bounds: Bounds) {
    let Some(which) = crate::mac_switches::ab_second() else { return };
    if crate::mac_switches::nobounds_count() == 0 && !crate::mac_switches::nobounds_all() {
        match cs.hash.as_str() {
            "28153514665eb0ad" => m.time_chain(plain.handle, 0),
            "4e65e4280be47b4b" => m.time_chain(plain.handle, 1),
            _ => {}
        }
    }
    use crate::mac_switches::SecondMade;
    let none = |why: SecondMade| {
        SECOND_MADE[why as usize].fetch_add(1, Ordering::Relaxed);
        m.no_second_pipeline(why);
    };
    // (Before any translation: a list names few of thousands.)
    if !crate::mac_switches::second_asked(which, &cs.hash) {
        return none(SecondMade::NotAsked);
    }
    let unchecked = bounds != Bounds::Checked;
    if unchecked && !which.with_nobounds() {
        tracing::info!(hash = %cs.hash, ?which, "VICTORY_METAL_AB: VICTORY_METAL_NOBOUNDS lists it; it runs alike in both halves");
        return none(SecondMade::NoBounds);
    }
    let all = which == crate::mac_switches::Second::Bounds;
    let made = || -> Result<bool, String> {
        let second = cs.translate_second(which)?;
        let first = cs.translated().ok_or("no first translation")?;
        let host = match &second {
            Some(host) if !binds_alike(host, &first.host) => return Err("it does not bind as the first".into()),
            Some(host) => host,
            None if all && !unchecked => &first.host,
            None => return Ok(false),
        };
        let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).map_err(|e| e.to_string())?;
        m.second_pipeline(&container, plain.handle, which, u64::from_str_radix(&cs.hash, 16).unwrap_or(0), unchecked || all).map(|()| true)
    };
    match made() {
        Ok(false) => none(SecondMade::Alike),
        Ok(true) => {
            SECOND_MADE[4].fetch_add(1, Ordering::Relaxed);
            // (Thousands of them: the bridge's line counts those.)
            if !all {
                tracing::info!(hash = %cs.hash, ?which, plain = format_args!("{:#x}", plain.handle), "VICTORY_METAL_AB: also built the second way");
            }
        }
        Err(e) => {
            tracing::warn!(hash = %cs.hash, ?which, error = %e, "VICTORY_METAL_AB: not built the second way; it runs alike in both halves");
            none(SecondMade::Failed);
        }
    }
}

/// mac: with `VICTORY_METAL_GPU_TIMES` set, a line per compute pipeline made
/// naming its shader: the console hash (as "shader translated" gives it), the
/// handle and the hash of the container the bridge's lines give ("compute
/// pipeline <handle> ... fnv ... max threads"), and the group size the
/// converter read. A group larger than the bridge's "max threads" is bound by
/// registers. Log only.
fn note_compute(hash: &str, handle: Handle, container: &[u8], threads: [u64; 3]) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_METAL_GPU_TIMES").is_some()) {
        return;
    }
    tracing::info!(
        hash,
        handle = format_args!("{handle:#x}"),
        fnv = format_args!("{:016x}", bridge_fnv(container)),
        threads = ?threads,
        dxil_bytes = container.len(),
        "metal compute pipeline"
    );
}

/// mac: with `VICTORY_METAL_GPU_TIMES` set, a line per render pipeline made
/// naming its shaders' console hashes and its handle, which the bridge's
/// "gpu by render pipeline" lines give (a pass's time goes by the first
/// pipeline it sets); `kind` is how it draws (vertex, mesh, the geometry
/// emulation), `merged` a merged run's variant. Log only.
fn note_graphics(shaders: &[Arc<Shader>], handle: Handle, kind: &str, merged: bool) {
    static COVERAGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *COVERAGE.get_or_init(|| crate::switch::on("VICTORY_LAMP_COVERAGE"))
        && shaders.iter().any(|s| s.stage == "pixel" && crate::lamp_log::follows(&s.hash))
        && let Some(m) = crate::metal::metal()
    {
        m.lamp_coverage(handle);
    }
    if COVERAGE.get().copied().unwrap_or(false)
        && let [a, b] = shaders
        && crate::lamp_log::surface_pair(&a.hash, &b.hash)
        && crate::switch::on("VICTORY_LAMP_WRITERS")
        && let Some(m) = crate::metal::metal()
    {
        m.surface_coverage(handle);
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (And for the brightness meter, which names the stages of a frame by pipeline.)
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_METAL_GPU_TIMES").is_some() || std::env::var("VICTORY_METAL_BLINK_METER").is_ok_and(|v| v == "2")) {
        return;
    }
    let hashes: Vec<&str> = shaders.iter().map(|s| s.hash.as_str()).collect();
    tracing::info!(hashes = ?hashes, handle = format_args!("{handle:#x}"), kind, merged, "metal render pipeline");
}

/// The bridge's hash of a pipeline's container: FNV-1a's 64-bit prime, but
/// started from 1469598103934665603 (FNV's offset basis without its last
/// digit, `metal-bridge.sh` `make_pipeline`), which this keeps so that the
/// hashes match the bridge's lines and `VICTORY_METAL_CONCURRENT_PIPES`.
fn bridge_fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(1_469_598_103_934_665_603, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
    })
}

/// Counts a pipeline made of kind `kind` (compute, vertex, mesh, geometry).
fn count_made(kind: usize, p: MetalPipeline) -> MetalPipeline {
    MADE[kind].fetch_add(1, Ordering::Relaxed);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_unmerged_vertex_layouts_can_be_shortened() {
        assert!(lean_allowed(false, false, false));
        assert!(!lean_allowed(true, false, false));
        assert!(!lean_allowed(false, true, false));
        assert!(!lean_allowed(false, false, true));
    }

    #[test]
    fn compute_reuse_is_per_translation_and_only_while_alive() {
        use std::sync::{Barrier, Mutex, Weak};
        let slot = Mutex::<Weak<u32>>::default();
        let other = Mutex::<Weak<u32>>::default();
        assert!(live_compute(Some(&slot), || None).is_none());
        let incomplete = live_compute(Some(&slot), || Some((11, false))).unwrap();
        let start = Barrier::new(4);
        let fresh = AtomicU64::new(0);
        let builds = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..4).map(|_| scope.spawn(|| {
                start.wait();
                live_compute(Some(&slot), || {
                    fresh.fetch_add(1, Ordering::Relaxed);
                    Some((12, true))
                }).unwrap()
            })).collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(fresh.load(Ordering::Relaxed), 1);
        assert_eq!(*incomplete, 11);
        assert!(builds.iter().all(|p| Arc::ptr_eq(p, &builds[0]) && **p == 12));
        let separate = live_compute(Some(&other), || Some((12, true))).unwrap();
        assert!(!Arc::ptr_eq(&separate, &builds[0]));
        let survivor = builds[0].clone();
        drop(builds);
        assert!(slot.lock().unwrap().upgrade().is_some());
        drop(survivor);
        assert!(slot.lock().unwrap().upgrade().is_none());
        assert_eq!(*live_compute(Some(&slot), || Some((13, true))).unwrap(), 13);
    }

    #[test]
    fn a_refused_optimization_does_not_cost_the_dispatch() {
        let mut attempts = Vec::new();
        let made = make_compute(Bounds::Unchecked, |unchecked| {
            attempts.push(unchecked);
            if unchecked { Err("optimized refused".into()) } else { Ok(83) }
        });
        assert_eq!(made, Ok((83, Bounds::Checked)));
        assert_eq!(attempts, [true, false]);
        for mode in [Bounds::Checked, Bounds::Both, Bounds::Unchecked] {
            attempts.clear();
            let made = make_compute(mode, |unchecked| {
                attempts.push(unchecked);
                Ok(28)
            });
            assert_eq!(made, Ok((28, mode)));
            assert_eq!(attempts, [mode == Bounds::Unchecked]);
        }
        let failed = make_compute::<()>(Bounds::Unchecked, |unchecked| {
            Err(if unchecked { "optimized refused" } else { "ordinary refused" }.into())
        });
        assert_eq!(failed, Err("ordinary refused".into()));
    }

    /// `VICTORY_METAL_AB=loops` on the title's own programs, each once by each
    /// of its outcomes: the light's gather in the switch's list is built a
    /// second way; a program of the list with no loop is alike; one the list
    /// leaves out is not translated again; one `VICTORY_METAL_NOBOUNDS` has is
    /// left to that. The counts are the bridge's line's.
    #[test]
    #[ignore = "needs VICTORY_TEST_MESH_DIR, VICTORY_METAL_AB=loops, VICTORY_LOOP_CONSTANTS=8bbcbda6008eaa37,4e65e4280be47b4b,191ecaed66eea3b1,af1349b9f5f9a1a6, VICTORY_METAL_NOBOUNDS=191ecaed66eea3b1"]
    fn each_outcome_of_the_second_translation_is_counted() {
        let dir = std::env::var_os("VICTORY_TEST_MESH_DIR").expect("the folder");
        let m = crate::metal::metal().expect("the bridge");
        use crate::mac_switches::{Second, SecondMade};
        let counts = || SECOND_MADE.iter().map(|n| n.load(Ordering::Relaxed)).collect::<Vec<_>>();
        let mut kept = Vec::new();
        for (hash, what, want) in [
            ("8bbcbda6008eaa37", "listed", None),
            ("4e65e4280be47b4b", "listed, no loop", Some(SecondMade::Alike)),
            ("c7feccae4e01e454", "not listed", Some(SecondMade::NotAsked)),
            ("191ecaed66eea3b1", "listed, and without bounds checks", Some(SecondMade::NoBounds)),
        ] {
            let before = counts();
            let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("{hash}.compute.cdxil"))).expect(hash);
            let p = MetalPipeline::new(&[super::super::shader("compute", &bytes)], None).unwrap_or_else(|| panic!("{hash}"));
            let after = counts();
            let moved: Vec<usize> = (0..5).filter(|&k| after[k] != before[k]).collect();
            assert_eq!(moved, [want.map_or(4, |w| w as usize)], "{hash}: {what}");
            kept.push(p);
        }
        // One that cannot be made the second way says so (its container is
        // gone; the hash is that of no bytes).
        let before = counts();
        let missing = Shader::for_test("compute", super::super::Translated {
            host: kept[0].stages[0].0.translated().unwrap().host.clone(),
            used: Vec::new(),
            format: false,
        });
        let pipeline = crate::metal::ComputePipeline { handle: kept[0].handle, threads: kept[0].threads };
        second_half(m, &missing, &pipeline, &kept[0].layout, Bounds::Checked);
        assert_eq!(counts()[SecondMade::Failed as usize], before[SecondMade::Failed as usize] + 1);
        assert_eq!(crate::mac_switches::ab_second(), Some(Second::Loops));
    }

    /// `VICTORY_METAL_AB=nofence` and `=slots` on the title's own programs: what
    /// their switch takes is built a second way, one `VICTORY_METAL_NOBOUNDS`
    /// lists too, and what it leaves out is not.
    #[test]
    #[ignore = "needs VICTORY_TEST_MESH_DIR, VICTORY_METAL_AB=nofence with VICTORY_NOFENCE=1 or =slots with VICTORY_HALVES_SITE_SLOTS=1, the halves' switches, VICTORY_METAL_NOBOUNDS=922e1d0ee1e19a85"]
    fn a_second_way_is_built_beside_no_bounds_checks() {
        use crate::mac_switches::{Second, SecondMade, nobounds_hash};
        let dir = std::env::var_os("VICTORY_TEST_MESH_DIR").expect("the folder");
        let which = crate::mac_switches::ab_second().expect("the switches");
        let (taken, left) = match which {
            Second::NoFence => ("8bbcbda6008eaa37", "922e1d0ee1e19a85"),
            Second::Slots => ("922e1d0ee1e19a85", "8bbcbda6008eaa37"),
            // (With VICTORY_METAL_BOUNDS_KEEP=4e65e4280be47b4b.)
            Second::Bounds => ("8bbcbda6008eaa37", "4e65e4280be47b4b"),
            other => panic!("{other:?}"),
        };
        assert!(nobounds_hash("922e1d0ee1e19a85"));
        for (hash, want) in [(taken, 4), (left, SecondMade::NotAsked as usize)] {
            let before: Vec<u64> = SECOND_MADE.iter().map(|n| n.load(Ordering::Relaxed)).collect();
            let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("{hash}.compute.cdxil"))).expect(hash);
            let p = MetalPipeline::new(&[super::super::shader("compute", &bytes)], None).unwrap_or_else(|| panic!("{hash}"));
            let moved: Vec<usize> = (0..5).filter(|&k| SECOND_MADE[k].load(Ordering::Relaxed) != before[k]).collect();
            assert_eq!(moved, [want], "{hash}, {which:?}");
            drop(p);
        }
    }

    /// `VICTORY_METAL_NOBOUNDS` on the title's own programs: each it lists, and
    /// the two whose encoders are timed, made from a folder of them
    /// (`VICTORY_TEST_MESH_DIR`, files `<hash>.compute.cdxil`) as the title's
    /// pipelines are. The bridge says each one's two pipelines.
    #[test]
    #[ignore = "needs VICTORY_TEST_MESH_DIR and VICTORY_METAL_NOBOUNDS"]
    fn the_listed_programs_are_built_both_ways() {
        let Some(dir) = std::env::var_os("VICTORY_TEST_MESH_DIR") else { return };
        let list = std::env::var("VICTORY_METAL_NOBOUNDS").expect("a list");
        let mut kept = Vec::new();
        for hash in list.split(',').chain(["28153514665eb0ad", "4e65e4280be47b4b"]) {
            let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("{hash}.compute.cdxil"))).expect(hash);
            let shader = Arc::new(Shader::new("compute", &bytes));
            assert_eq!(shader.hash, hash);
            kept.push(MetalPipeline::new(&[shader], None).expect(hash));
        }
        println!("{} pipelines of the title's made", kept.len());
    }

    /// `VICTORY_METAL_PULL_MERGE` on a folder of the title's mesh programs
    /// (`VICTORY_TEST_MESH_DIR`, files `*.mesh.cdxil`): each that has a
    /// compute form has the merged one too, which binds as the plain one
    /// and builds. Says how many, and the thread groups' limits' least.
    #[test]
    #[ignore = "needs VICTORY_TEST_MESH_DIR"]
    fn the_titles_mesh_programs_have_merged_forms() {
        let Some(dir) = std::env::var_os("VICTORY_TEST_MESH_DIR") else { return };
        let m = crate::metal::metal().expect("the Metal bridge");
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .expect("the folder")
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.to_string_lossy().ends_with(".mesh.cdxil"))
            .collect();
        files.sort();
        let (mut no_form, mut merged, mut refused, mut user_most) = (0, 0, Vec::new(), 0);
        for path in &files {
            let bytes = std::fs::read(path).expect("a program");
            let ms = Shader::new("mesh", &bytes);
            let Some(pulled) = super::super::translate_pull(&ms, false, None) else {
                no_form += 1;
                continue;
            };
            let plain = match pull_compute("test", &pulled, m) {
                Ok(p) => p,
                Err(e) => {
                    println!("{}: the plain form does not build: {e}", path.display());
                    no_form += 1;
                    continue;
                }
            };
            user_most = user_most.max(plain.layout.stages[0].user_data.map_or(0, |(_, n)| n));
            match merged_pull(&ms, &pulled, &plain, m) {
                Some(_) => merged += 1,
                None => refused.push(path.display().to_string()),
            }
        }
        println!("mesh programs {}: no compute form {no_form}, merged forms {merged}, refused {}; most user data {user_most} dwords", files.len(), refused.len());
        assert!(refused.is_empty(), "{refused:?}");
        assert!(merged > 0);
    }

    #[test]
    fn fnv_is_the_bridges() {
        // The bridge's loop over these bytes gives these.
        assert_eq!(bridge_fnv(b""), 0x1465_0fb0_739d_0383);
        assert_eq!(bridge_fnv(b"a"), 0x44bd_8ad4_73cd_9906);
        assert_eq!(bridge_fnv(b"foobar"), 0x88fa_d7c0_a8ff_07f2);
    }

    #[test]
    fn d3d12_render_state_values_become_metals() {
        // ZERO, ONE, SRC_ALPHA, INV_SRC_ALPHA, DEST_COLOR, BLEND_FACTOR.
        let got: Vec<u64> = [1, 2, 5, 6, 9, 14].iter().map(|&b| blend_factor(D3D12_BLEND(b))).collect();
        assert_eq!(got, [0, 1, 4, 5, 6, 11]);
        assert_eq!(blend_op(D3D12_BLEND_OP_REV_SUBTRACT), 2);
        assert_eq!(compare(D3D12_COMPARISON_FUNC_LESS_EQUAL), 3);
        assert_eq!(compare(D3D12_COMPARISON_FUNC(0)), 7);
        assert_eq!(stencil_op(D3D12_STENCIL_OP_REPLACE), 2);
        assert_eq!(write_mask(0xf), 0xf);
        assert_eq!(write_mask(1), 8, "red");
        assert_eq!(write_mask(8), 1, "alpha");
    }

    #[test]
    fn listed_dual_source_factors_reach_the_first_attachment() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        g.blend.IndependentBlendEnable = true.into();
        let b = &mut g.blend.RenderTarget[0];
        b.BlendEnable = true.into();
        b.SrcBlend = D3D12_BLEND_ONE;
        b.DestBlend = D3D12_BLEND_SRC1_COLOR;
        b.SrcBlendAlpha = D3D12_BLEND_ONE;
        b.DestBlendAlpha = D3D12_BLEND_SRC1_ALPHA;
        let (t, ..) = graphics(&g).unwrap();
        assert_eq!(t.blend[0], blend_word(true, [1, 15, 0], [1, 17, 0], 15));
        assert_eq!(t.colors[0], mtl::RGBA8_UNORM);
        assert_eq!(t.colors[1..], [0; 7]);
    }

    /// `VICTORY_D16S8_BIAS`: the bias of a pipeline for the console's 16-bit
    /// depth with stencil is 256 times the title's, whichever of the two
    /// subobjects comes first, and of no other; without it none is.
    #[test]
    fn the_bias_of_16_bit_depth_with_stencil_is_scaled() {
        #[repr(C)]
        struct RasterSub(u32, D3D12_RASTERIZER_DESC);
        let raster = RasterSub(10, D3D12_RASTERIZER_DESC { DepthBias: -12, DepthBiasClamp: 0.25, SlopeScaledDepthBias: -1.5, ..Default::default() });
        for (format, raster_first, want) in [(118u32, true, -3072.0), (118, false, -3072.0), (20, true, -12.0), (40, false, -12.0)] {
            let mut g = GraphicsState::default();
            let depth = [16u32, format];
            // SAFETY: whole subobjects of types 10 and 16.
            unsafe {
                if raster_first {
                    g.read(10, (&raw const raster).cast());
                }
                g.read(16, depth.as_ptr().cast());
                if !raster_first {
                    g.read(10, (&raw const raster).cast());
                }
            }
            assert_eq!(depth_bias(&g, true), want, "format {format}");
            assert_eq!(depth_bias(&g, false), -12.0, "format {format}, without the switch");
            assert_eq!((g.rasterizer.DepthBias, g.rasterizer.DepthBiasClamp, g.rasterizer.SlopeScaledDepthBias), (-12, 0.25, -1.5));
            assert_eq!(g.depth_format.0, if format == 40 { 40 } else { 20 });
        }
    }

    #[test]
    fn wire_replay_excludes_blended_cutout_and_order_dependent_draws() {
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 3;
        g.depth_format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(20);
        assert!(!scene_wire(&g, &g.blend, false));
        g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
        assert!(scene_wire(&g, &g.blend, false));
        g.blend.IndependentBlendEnable = true.into();
        g.blend.RenderTarget[2].BlendEnable = true.into();
        assert!(!scene_wire(&g, &g.blend, false));
        g.blend.RenderTarget[2].BlendEnable = false.into();
        g.blend.RenderTarget[2].LogicOpEnable = true.into();
        assert!(!scene_wire(&g, &g.blend, false));
        g.blend.RenderTarget[2].LogicOpEnable = false.into();
        g.blend.AlphaToCoverageEnable = true.into();
        assert!(!scene_wire(&g, &g.blend, false));
        g.blend.AlphaToCoverageEnable = false.into();
        for face in [&mut g.depth.FrontFace, &mut g.depth.BackFace] {
            face.StencilFailOp = D3D12_STENCIL_OP_KEEP;
            face.StencilDepthFailOp = D3D12_STENCIL_OP_ZERO;
            face.StencilPassOp = D3D12_STENCIL_OP_REPLACE;
        }
        assert!(scene_wire(&g, &g.blend, true));
        g.depth.FrontFace.StencilPassOp = D3D12_STENCIL_OP_INCR;
        assert!(!scene_wire(&g, &g.blend, true));
        g.targets.NumRenderTargets = 2;
        assert!(!scene_wire(&g, &g.blend, false));
    }

    #[test]
    fn graphics_state_becomes_targets_depth_and_raster() {
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[0] = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(28);
        g.targets.RTFormats[1] = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(10);
        g.depth_format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(20);
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        g.rasterizer.FrontCounterClockwise = true.into();
        let (t, d, used, r) = graphics(&g).unwrap();
        assert_eq!(t.colors[..3], [mtl::RGBA8_UNORM, mtl::RGBA16_FLOAT, 0]);
        assert_eq!((t.depth, t.stencil), (mtl::DEPTH32_FLOAT_STENCIL8, mtl::DEPTH32_FLOAT_STENCIL8));
        assert_eq!(t.topology, 3);
        assert!(used);
        assert_eq!((d.compare, d.write, d.stencil), (1, 1, 0), "less, written, no stencil");
        assert_eq!((r.cull, r.winding, r.clip), (0, 1, 0));
        // D3D12's default blend: one, zero, add, every channel.
        assert_eq!(t.blend[0], blend_word(false, [1, 0, 0], [1, 0, 0], 15));
    }
}
