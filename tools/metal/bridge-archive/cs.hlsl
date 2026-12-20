// A compute program for tools/metal/bridge-archive/run.sh; @K@ makes each copy a different pipeline.
#define RS "RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=4, b0)"
struct C { uint src; uint dst; uint n; uint pad; };
ConstantBuffer<C> c : register(b0);
[RootSignature(RS)]
[numthreads(64, 1, 1)] void main(uint i : SV_DispatchThreadID) {
    if (i >= c.n) return;
    RWBuffer<uint> dst = ResourceDescriptorHeap[c.dst];
    dst[i] = i * @K@ + 1;
}
