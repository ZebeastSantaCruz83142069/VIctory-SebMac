// Test programs for the kernel that stands in for short passes (VICTORY_METAL_SMALL_PASSES; src/metal/tests.rs,
// a_small_pass_as_a_kernel_gives_the_passs_picture): one triangle over the whole target, its coordinate 0 to 1 over
// the target, and a weighted sum of pairs of samples either side of it along x or y, all resources from the heap.
// Built with no root signature: the test gives each stage its own.
cbuffer UserData : register(b0, space0) { uint4 ud; };  // the slots of the weights, texture and constants; 0 x, 1 y

struct V { float4 position : SV_Position; float2 uv : TEXCOORD0; };

V vs_main(uint id : SV_VertexID)
{
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.position = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}

float4 ps_main(V v) : SV_Target0
{
    ByteAddressBuffer weights = ResourceDescriptorHeap[ud.x];
    Texture2D<float4> from = ResourceDescriptorHeap[ud.y];
    ByteAddressBuffer constants = ResourceDescriptorHeap[ud.z];
    SamplerState s = SamplerDescriptorHeap[0];
    float2 way = ud.w == 0 ? float2(asfloat(constants.Load(0)), 0) : float2(0, asfloat(constants.Load(4)));
    int pairs = min((int)constants.Load(8), 97);
    float level = asfloat(constants.Load(120));
    float3 sum = 0;
    for (int i = 0; i < pairs; i++)
    {
        float2 pair = asfloat(weights.Load2(8 * i));
        float3 both = from.SampleLevel(s, mad(way, -pair.x, v.uv), level).rgb + from.SampleLevel(s, mad(way, pair.x, v.uv), level).rgb;
        sum = mad(pair.y, both, sum);
    }
    return float4(sum, 1);
}
