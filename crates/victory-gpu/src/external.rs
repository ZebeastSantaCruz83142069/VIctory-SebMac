//! Host work that a host library records into a title's command list in
//! place of a console one (the host's FidelityFX upscaler, say): the host
//! device, a title texture's host copy in the state the library is told,
//! and the host list itself.

use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};

use crate::object::Object;

/// The host D3D12 device, created on first use; `None` without a host GPU.
pub fn host_device() -> Option<ID3D12Device> {
    crate::host::host().map(|h| h.device.clone())
}

/// A title texture's host copy, moved to the host resource `state` in the
/// title list `list`, and the state it is in: `state` without the bits the
/// host copy cannot take (see `host::legal_state`). What the list records
/// next finds it there and must leave it there. The list holds the texture
/// until it is reset. `None` for a buffer, or without a host list.
pub fn host_texture(
    list: *const Object,
    resource: *const Object,
    state: u32,
) -> Option<(ID3D12Resource, u32)> {
    let host = crate::list::host_list(list)?;
    let texture = crate::resource::host_resource(resource)?.clone();
    crate::list::ensure_state(host, resource, state);
    let state = crate::host::legal_state(&texture, state);
    Some((texture, state))
}

/// mac: whether the native Metal backend is asked for (`VICTORY_GPU=metal`),
/// where there is no host list and [`metal_upscale`] records instead.
pub fn metal_on() -> bool {
    crate::metal::on()
}

/// mac: an upscaling for the Metal backend's own upscaler
/// (`VICTORY_METAL_UPSCALER=metalfx`): the title's textures (`exposure`
/// null: none) and the constants the Metal library reads
/// (`crate::list::metal::Upscale`).
pub struct MetalUpscale {
    pub color: *const Object,
    pub depth: *const Object,
    pub motion: *const Object,
    pub exposure: *const Object,
    pub output: *const Object,
    pub constants: [u32; 20],
}

/// mac: records `asked` in the title list `list` where it stands, in place
/// of the title's own upscaling. Gives each texture's Metal pixel format,
/// width and height (colour, depth, motion vectors, exposure, output), or
/// why nothing was recorded.
pub fn metal_upscale(list: *const Object, asked: &MetalUpscale) -> Result<[[u64; 3]; 5], &'static str> {
    let this = |object: *const Object| object.cast_mut().cast();
    crate::list::metal::upscale(
        this(list),
        &crate::list::metal::Upscale {
            color: this(asked.color),
            depth: this(asked.depth),
            motion: this(asked.motion),
            exposure: this(asked.exposure),
            output: this(asked.output),
            constants: asked.constants,
        },
    )
}

/// Runs `f` with the host list behind the title list `list` (open for
/// recording); `None` without one. What `f` binds (descriptor heaps, root
/// signatures, pipeline) is replaced before the list's next draw or
/// dispatch.
pub fn record<R>(
    list: *const Object,
    f: impl FnOnce(&ID3D12GraphicsCommandList) -> R,
) -> Option<R> {
    let mut out = None;
    crate::list::with_state(list, |host, state| {
        out = Some(f(&host.list));
        state.host_state_lost();
    });
    out
}
