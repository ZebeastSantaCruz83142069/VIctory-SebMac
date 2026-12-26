// VICTORY_METAL_R8_ATOMICS (src/list/metal.rs tests): textures of unsigned numbers, by their heap slots.
// `mark`: bit x & 7 of texel (x, y) of ud.x, by an atomic operation, as the title's programs mark.
// `read`: ud.y through a read-only view into ud.z, a texel to a texel.
cbuffer U : register(b0) { uint4 ud; };

[numthreads(8, 8, 1)]
void mark(uint2 at : SV_DispatchThreadID)
{
    RWTexture2D<uint> marked = ResourceDescriptorHeap[ud.x];
    InterlockedOr(marked[at], 1u << (at.x & 7));
}

[numthreads(8, 8, 1)]
void read(uint2 at : SV_DispatchThreadID)
{
    Texture2D<uint> from = ResourceDescriptorHeap[ud.y];
    RWTexture2D<uint> to = ResourceDescriptorHeap[ud.z];
    to[at] = from.Load(int3(at, 0));
}
