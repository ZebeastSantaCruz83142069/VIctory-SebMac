// A test program for a heap sampler's LOD bias (src/metal/tests.rs,
// a_heap_samplers_lod_bias_by_the_converters_flags): one texture and one
// sampler from the directly indexed heaps, sampled the four ways a pixel
// program can, at `scale` of the texture a pixel. Drawn with draw-test.hlsl's
// vs_main. Built with no root signature: the test gives each stage its own.
cbuffer UserData : register(b0, space0)
{
    uint4 ud;  // the texture's and the sampler's heap index, the way (0 to 3)
    float4 f;  // texture coordinates a pixel, SampleLevel's level, SampleBias's bias
};

struct V { float4 position : SV_Position; };

float4 ps_main(V v) : SV_Target0
{
    Texture2D<float4> tex = ResourceDescriptorHeap[ud.x];
    SamplerState s = SamplerDescriptorHeap[ud.y];
    float2 uv = v.position.xy * f.x;
    float4 plain = tex.Sample(s, uv);
    float4 level = tex.SampleLevel(s, uv, f.y);
    float4 bias = tex.SampleBias(s, uv, f.z);
    float4 grad = tex.SampleGrad(s, uv, float2(f.x, 0), float2(0, f.x));
    return ud.z == 0 ? plain : ud.z == 1 ? level : ud.z == 2 ? bias : grad;
}
