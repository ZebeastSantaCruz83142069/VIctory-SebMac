// VICTORY_METAL_R8_ATOMICS (src/list/metal.rs tests): textures of unsigned numbers, by their heap slots.
// `mark`: bit x & 7 of texel (x, y) of ud.x, by an atomic operation, as the title's programs mark.
// `read`: ud.y through a read-only view into ud.z, a texel to a texel.
// ud.w carries the width and height. The last threadgroup is only half full.
cbuffer U : register(b0) { uint4 ud; };

[numthreads(8, 8, 1)]
void mark(uint2 at : SV_DispatchThreadID)
{
    if (at.x >= (ud.w & 0xffffu) || at.y >= (ud.w >> 16)) return;
    RWTexture2D<uint> marked = ResourceDescriptorHeap[ud.x];
    InterlockedOr(marked[at], 1u << (at.x & 7));
}

[numthreads(8, 8, 1)]
void read(uint2 at : SV_DispatchThreadID)
{
    if (at.x >= (ud.w & 0xffffu) || at.y >= (ud.w >> 16)) return;
    Texture2D<uint> from = ResourceDescriptorHeap[ud.y];
    RWTexture2D<uint> to = ResourceDescriptorHeap[ud.z];
    to[at] = from.Load(int3(at, 0));
}

// Genuine array views. The layer is relative to each descriptor's base,
// passed in ud.y for the atomic and ud.x for the transfer.
[numthreads(8, 8, 1)]
void mark_array(uint2 at : SV_DispatchThreadID)
{
    if (at.x >= (ud.w & 0xffffu) || at.y >= (ud.w >> 16)) return;
    RWTexture2DArray<uint> marked = ResourceDescriptorHeap[ud.x];
    InterlockedOr(marked[uint3(at, ud.y)], 1u << (at.x & 7));
}

[numthreads(8, 8, 1)]
void read_array(uint2 at : SV_DispatchThreadID)
{
    if (at.x >= (ud.w & 0xffffu) || at.y >= (ud.w >> 16)) return;
    Texture2DArray<uint> from = ResourceDescriptorHeap[ud.y];
    RWTexture2DArray<uint> to = ResourceDescriptorHeap[ud.z];
    to[uint3(at, ud.x)] = from.Load(int4(at, ud.x, 0));
}
