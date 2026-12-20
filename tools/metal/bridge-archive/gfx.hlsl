// Vertex, mesh and pixel programs for tools/metal/bridge-archive/run.sh; @K@ makes each copy different programs.
#define RS "RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=4, b0)"
struct C { float4 v; };
ConstantBuffer<C> c : register(b0);
struct V { float4 at : SV_Position; float4 colour : COLOR0; };
V corner(uint i) {
    V v;
    v.at = float4(i == 1 ? 3 : -1, i == 2 ? 3 : -1, 0, 1);
    v.colour = c.v * @K@ + i;
    return v;
}
[RootSignature(RS)] V vs(uint i : SV_VertexID) { return corner(i); }
[RootSignature(RS)]
[outputtopology("triangle")]
[numthreads(1, 1, 1)] void ms(out vertices V v[3], out indices uint3 t[1]) {
    SetMeshOutputCounts(3, 1);
    for (uint i = 0; i < 3; i++) v[i] = corner(i);
    t[0] = uint3(0, 1, 2);
}
[RootSignature(RS)] float4 ps(V v) : SV_Target0 { return frac(v.colour * @K@ + 0.25); }
