#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Emit the optional contact-lighting pass into the native Metal bridge.
cat <<'OBJC'
// CONTACT_RAYS_BEGIN
// The geometry is a private view-space proxy of the current visible surfaces.
// It never replaces the title's acceleration structures or writes its memory.
enum { CR_W = 160, CR_H = 90, CR_FACES = (CR_W-1)*(CR_H-1)*2 };
struct contact_view { uint32_t width, height; float tan_y; uint32_t report; };

static NSString *const CONTACT_SOURCE =
    @"#include <metal_stdlib>\n"
    "#include <metal_raytracing>\n"
    "using namespace metal;\n"
    "using namespace raytracing;\n"
    "struct ContactView { uint width, height; float tan_y; uint report; };\n"
    "constant uint X = 160, Y = 90;\n"
    "\n"
    "// Match the nearest integer depth tap in ambient_gather, including the\n"
    "// half-pixel offset. The input already holds linear camera-space Z.\n"
    "static float3 point_at(device const float *depth, constant ContactView &v, uint i) {\n"
    "    float z = depth[i];\n"
    "    if (!isfinite(z) || z < 0.15f || z > 50.0f) return float3(0);\n"
    "    float2 size(v.width, v.height);\n"
    "    float2 tap = floor((float2(i%X, i/X)+0.5f)*size/float2(X,Y)) + 0.5f;\n"
    "    float2 ndc = tap * (2.0f / size) - 1.0f;\n"
    "    return float3(ndc * float2(size.x/size.y, -1.0f) * (v.tan_y*z), z);\n"
    "}\n"
    "static bool continuous(float a, float b) {\n"
    "    return min(a,b) > 0.0f && abs(a-b) < 0.075f*min(a,b);\n"
    "}\n"
    "static void emit_face(device packed_float3 *out, float3 a, float3 b, float3 c) {\n"
    "    // A rejected triangle is degenerate. No old vertices survive a cut.\n"
    "    if (!continuous(a.z,b.z) || !continuous(a.z,c.z) || !continuous(b.z,c.z)) {\n"
    "        a = b = c = float3(0);\n"
    "    }\n"
    "    out[0] = packed_float3(a);\n"
    "    out[1] = packed_float3(b);\n"
    "    out[2] = packed_float3(c);\n"
    "}\n"
    "kernel void contact_mesh(device const float *z [[buffer(0)]], constant ContactView &v [[buffer(1)]],\n"
    "                         device packed_float3 *verts [[buffer(2)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x >= X-1 || p.y >= Y-1) return;\n"
    "    uint i = p.y*X+p.x, at = 6*(p.y*(X-1)+p.x);\n"
    "    float3 a=point_at(z,v,i), b=point_at(z,v,i+1), c=point_at(z,v,i+X), d=point_at(z,v,i+X+1);\n"
    "    emit_face(verts+at, a,b,c);\n"
    "    emit_face(verts+at+3, c,b,d);\n"
    "}\n"
    "constant float2 ring[8] = {float2(1,0),float2(.70710678f,.70710678f),float2(0,1),float2(-.70710678f,.70710678f),\n"
    "    float2(-1,0),float2(-.70710678f,-.70710678f),float2(0,-1),float2(.70710678f,-.70710678f)};\n"
    "\n"
    "kernel void contact_trace(device const float *z [[buffer(0)]], constant ContactView &v [[buffer(1)]],\n"
    "                          primitive_acceleration_structure scene [[buffer(2)]],\n"
    "                          device float *visibility [[buffer(3)]], device atomic_uint *stats [[buffer(4)]],\n"
    "                          uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= X || at.y >= Y) return;\n"
    "    uint i=at.y*X+at.x;\n"
    "    // Zero marks an untraced lane. Actual visibility is always at least 0.88.\n"
    "    visibility[i]=0.0f;\n"
    "    if (at.x == 0 || at.y == 0 || at.x+1 == X || at.y+1 == Y) return;\n"
    "    float3 p=point_at(z,v,i);\n"
    "    if (p.z == 0 || p.z > 30.0f) return;\n"
    "    float3 l=point_at(z,v,i-1), r=point_at(z,v,i+1), t=point_at(z,v,i-X), b=point_at(z,v,i+X);\n"
    "    if (!continuous(p.z,l.z) || !continuous(p.z,r.z) || !continuous(p.z,t.z) || !continuous(p.z,b.z)) return;\n"
    "    // Take the flatter difference across each axis, avoiding normals across\n"
    "    // a crease. Positive camera Z points into the scene.\n"
    "    float3 dx=abs(p.z-l.z) < abs(r.z-p.z) ? p-l : r-p;\n"
    "    float3 dy=abs(p.z-t.z) < abs(b.z-p.z) ? p-t : b-p;\n"
    "    float3 n=cross(dx,dy);\n"
    "    if (dot(n,n) < 1e-15f || dot(dx,dx)<1e-12f) return;\n"
    "    n=normalize(n);\n"
    "    if (dot(n,p)>0) n=-n;\n"
    "    float3 x=normalize(dx), y=cross(n,x);\n"
    "    float radius=clamp(p.z*0.14f,0.32f,1.1f);\n"
    "    float bias=max(.003f, p.z*0.002f);\n"
    "    intersector<triangle_data> query;\n"
    "    query.assume_geometry_type(geometry_type::triangle);\n"
    "    float shade=0.0f;\n"
    "    uint hits=0;\n"
    "    for (uint k=0; k<8; ++k) {\n"
    "        float3 d=(ring[k].x*x+ring[k].y*y)*0.8660254f+n*0.5f;\n"
    "        ray probe(p+n*bias,d,bias,radius);\n"
    "        auto hit=query.intersect(probe,scene);\n"
    "        if (hit.type == intersection_type::triangle) {\n"
    "            hits++;\n"
    "            shade += 1.0f-smoothstep(bias,radius,hit.distance);\n"
    "        }\n"
    "    }\n"
    "    if (v.report) {\n"
    "        atomic_fetch_add_explicit(stats, 8u, memory_order_relaxed);\n"
    "        if (hits) atomic_fetch_add_explicit(stats+1, hits, memory_order_relaxed);\n"
    "    }\n"
    "    // Distant, undersampled contacts fade to the original light estimate.\n"
    "    float fade=1.0f-smoothstep(12.0f,30.0f,p.z);\n"
    "    visibility[i]=1.0f-min(0.12f, shade*0.04f)*fade;\n"
    "}\n"
    "kernel void contact_apply(device const float *z [[buffer(0)]], device const float *visibility [[buffer(1)]],\n"
    "                          device const float4 *input [[buffer(2)]], device float4 *out [[buffer(3)]],\n"
    "                          uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= X || at.y >= Y) return;\n"
    "    uint i=at.y*X+at.x;\n"
    "    float light=visibility[i];\n"
    "    // Never darken a receiver rejected by the trace across a depth break.\n"
    "    if (light == 0.0f) light=1.0f;\n"
    "    else if (at.x && at.y && at.x+1<X && at.y+1<Y && z[i] > 0 && z[i] <= 30.0f) {\n"
    "        float total=4.0f*light, weight=4.0f;\n"
    "        for (uint k=0;k<4;++k) {\n"
    "            uint j=k==0?i-1:k==1?i+1:k==2?i-X:i+X;\n"
    "            if (!continuous(z[i],z[j])) continue;\n"
    "            float w=1.0f-smoothstep(.01f,.06f,abs(z[j]-z[i])/z[i]);\n"
    "            float other=visibility[j];\n"
    "            total+=w*(other == 0.0f ? 1.0f : other); weight+=w;\n"
    "        }\n"
    "        light=clamp(total/weight,0.88f,1.0f);\n"
    "    }\n"
    "    // Preserve hue and directional ratios. Only this frame's raise reads out.\n"
    "    for (uint k=0;k<3;++k) out[3*i+k]=input[3*i+k]*light;\n"
    "}\n";

// Presentation can use unretained command buffers. These resources share the
// ambient grid's lifetime and its main-queue fence. No allocation per frame.
static id<MTLComputePipelineState> contact_geometry, contact_query, contact_filter;
static id<MTLBuffer> contact_vertices, contact_scratch, contact_visibility, contact_lit, contact_unused;
static MTLPrimitiveAccelerationStructureDescriptor *contact_description;
static id<MTLAccelerationStructure> contact_scene;
static _Atomic int contact_state; // 0 idle, 1 compiling, 2 usable, -1 disabled
static id<MTLComputePipelineState> contact_kernel(id<MTLLibrary> library, NSString *name)
{
    id<MTLFunction> function = [library newFunctionWithName:name];
    if (!function) return nil;
    NSError *error = nil;
    id<MTLComputePipelineState> p = [device newComputePipelineStateWithFunction:function error:&error];
    if (!p) fprintf(stderr, "victory_metal: contact ray pipeline %s: %s\n", name.UTF8String,
                    error.localizedDescription.UTF8String ?: "unavailable");
    return p;
}

static BOOL contact_setup(void)
{
    if (!device.supportsRaytracing) return NO;
    MTLCompileOptions *options = [MTLCompileOptions new];
    options.mathMode = MTLMathModeSafe;
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:CONTACT_SOURCE options:options error:&error];
    if (!library) {
        fprintf(stderr, "victory_metal: contact rays: %s\n", error.localizedDescription.UTF8String ?: "no library");
        return NO;
    }
    contact_geometry = contact_kernel(library, @"contact_mesh");
    contact_query = contact_kernel(library, @"contact_trace");
    contact_filter = contact_kernel(library, @"contact_apply");
    if (!contact_geometry || !contact_query || !contact_filter) return NO;
    contact_vertices = [device newBufferWithLength:CR_FACES*3*12 options:MTLResourceStorageModePrivate];
    contact_lit = [device newBufferWithLength:CR_W*CR_H*48 options:MTLResourceStorageModePrivate];
    contact_visibility = [device newBufferWithLength:CR_W*CR_H*4 options:MTLResourceStorageModePrivate];
    contact_unused = [device newBufferWithLength:8 options:MTLResourceStorageModePrivate];
    if (!contact_vertices || !contact_lit || !contact_visibility || !contact_unused) return NO;
    MTLAccelerationStructureTriangleGeometryDescriptor *mesh = [MTLAccelerationStructureTriangleGeometryDescriptor descriptor];
    mesh.vertexBuffer = contact_vertices;
    mesh.vertexFormat = MTLAttributeFormatFloat3;
    mesh.vertexStride = 12;
    mesh.triangleCount = CR_FACES;
    mesh.opaque = YES;
    contact_description = [MTLPrimitiveAccelerationStructureDescriptor descriptor];
    contact_description.geometryDescriptors = @[mesh];
    contact_description.usage = MTLAccelerationStructureUsagePreferFastBuild;
    MTLAccelerationStructureSizes sizes = [device accelerationStructureSizesWithDescriptor:contact_description];
    if (!sizes.accelerationStructureSize || !sizes.buildScratchBufferSize) return NO;
    contact_scratch = [device newBufferWithLength:sizes.buildScratchBufferSize options:MTLResourceStorageModePrivate];
    contact_scene = [device newAccelerationStructureWithSize:sizes.accelerationStructureSize];
    return contact_scratch && contact_scene;
}

static void contact_start(void)
{
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const char *s = getenv("VICTORY_METAL_CONTACT_RAYS");
        if (!s || strcmp(s,"1")) return;
        if (![device supportsFamily:MTLGPUFamilyApple9] || !device.supportsRaytracing) {
            atomic_store(&contact_state, -1);
            fprintf(stderr, "victory_metal: contact rays off: requires Apple GPU family 9 or later with Metal ray tracing\n");
            return;
        }
        atomic_store(&contact_state, 1);
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
            @autoreleasepool {
                BOOL ready = contact_setup();
                atomic_store(&contact_state, ready ? 2 : -1);
                fprintf(stderr, "victory_metal: VICTORY_METAL_CONTACT_RAYS=1: %s\n",
                        ready ? "visible depth mesh ready" : "unavailable, unchanged ambient light");
            }
        });
    });
}

static BOOL contact_camera(const void *bytes, NSUInteger length, struct contact_view *view)
{
    // Same scalar layout as AmbientSet. A flat estimate has no geometry.
    if (!bytes || length < 40) return NO;
    struct { float level, strength, radius, near_z, tan_y, follow, most; uint32_t width, height, flat; } a;
    memcpy(&a, bytes, sizeof(a));
    if (a.flat || !isfinite(a.near_z) || a.near_z <= 0 || !isfinite(a.tan_y) || a.tan_y < .05f || a.tan_y > 4 ||
        a.width < CR_W || a.height < CR_H || a.width > 8192 || a.height > 8192) return NO;
    *view = (struct contact_view){a.width, a.height, a.tan_y, 0};
    return YES;
}

// Called under submit_lock after ending the fresh gather. Every successful
// encoder advances the same fence, even if the next encoder cannot be made.
static BOOL contact_encode(id<MTLCommandBuffer> command, id<MTLFence> full, id<MTLFence> geometry,
                           id<MTLBuffer> depth, id<MTLBuffer> points,
                           struct contact_view view, id<MTLBuffer> counters)
{
    if (!command || !full || depth.length < CR_W*CR_H*4 || points.length < CR_W*CR_H*48) return NO;
    if (counters && counters.length < 8) return NO;
    view.report = counters != nil;
    MTLSize grid = MTLSizeMake(CR_W/8,(CR_H+3)/4,1), threads = MTLSizeMake(8,4,1);
    id<MTLComputeCommandEncoder> mesh = [command computeCommandEncoder];
    if (!mesh) return NO;
    [mesh waitForFence:full];
    [mesh setComputePipelineState:contact_geometry];
    [mesh setBuffer:depth offset:0 atIndex:0];
    [mesh setBytes:&view length:sizeof(view) atIndex:1];
    [mesh setBuffer:contact_vertices offset:0 atIndex:2];
    [mesh dispatchThreadgroups:grid threadsPerThreadgroup:threads];
    [mesh updateFence:full];
    if (geometry) [mesh updateFence:geometry];
    [mesh endEncoding];

    id<MTLAccelerationStructureCommandEncoder> build = [command accelerationStructureCommandEncoder];
    if (!build) return NO;
    [build waitForFence:full];
    [build buildAccelerationStructure:contact_scene descriptor:contact_description
                        scratchBuffer:contact_scratch scratchBufferOffset:0];
    [build updateFence:full];
    if (geometry) [build updateFence:geometry];
    [build endEncoding];

    id<MTLComputeCommandEncoder> trace = [command computeCommandEncoder];
    if (!trace) return NO;
    [trace waitForFence:full];
    [trace setComputePipelineState:contact_query];
    [trace setBuffer:depth offset:0 atIndex:0];
    [trace setBytes:&view length:sizeof(view) atIndex:1];
    [trace setAccelerationStructure:contact_scene atBufferIndex:2];
    [trace setBuffer:contact_visibility offset:0 atIndex:3];
    [trace setBuffer:counters ?: contact_unused offset:0 atIndex:4];
    [trace dispatchThreadgroups:grid threadsPerThreadgroup:threads];
    [trace memoryBarrierWithScope:MTLBarrierScopeBuffers];
    [trace setComputePipelineState:contact_filter];
    [trace setBuffer:depth offset:0 atIndex:0];
    [trace setBuffer:contact_visibility offset:0 atIndex:1];
    [trace setBuffer:points offset:0 atIndex:2];
    [trace setBuffer:contact_lit offset:0 atIndex:3];
    [trace dispatchThreadgroups:grid threadsPerThreadgroup:threads];
    [trace updateFence:full];
    if (geometry) [trace updateFence:geometry];
    [trace endEncoding];
    return YES;
}

static BOOL contact_run(id<MTLCommandBuffer> command, id<MTLFence> full, id<MTLFence> geometry,
                        id<MTLBuffer> depth, id<MTLBuffer> points, struct contact_view view)
{
    // submit_lock serializes this check. A replacement queue starts a new
    // fence chain and cannot order reuse of the previous queue's scratch.
    static id<MTLFence> first_full;
    if (!first_full) first_full = full;
    if (full != first_full) {
        atomic_store(&contact_state, -1);
        fprintf(stderr, "victory_metal: contact rays disabled: title fence replaced\n");
        return NO;
    }
    static uint64_t emitted;
    const uint64_t n = ++emitted;
    id<MTLBuffer> stats = nil;
    if (n == 1 || n % 300 == 0) {
        stats = [device newBufferWithLength:8 options:MTLResourceStorageModeShared];
        if (stats) memset(stats.contents, 0, 8);
    }
    if (!contact_encode(command, full, geometry, depth, points, view, stats)) {
        atomic_store(&contact_state, -1);
        fprintf(stderr, "victory_metal: contact rays disabled: encoder unavailable\n");
        return NO;
    }
    // Sample statistics sparsely, but observe errors on every submitted pass.
    [command addCompletedHandler:^(id<MTLCommandBuffer> b) {
        if (b.status != MTLCommandBufferStatusCompleted) {
            if (atomic_exchange(&contact_state, -1) == 2)
                fprintf(stderr, "victory_metal: contact rays disabled: command failed\n");
            return;
        }
        if (!stats) return;
        const uint32_t *values = stats.contents;
        fprintf(stderr, "victory_metal: contact pass %llu: %u rays, %u hits (visible depth only)\n",
                (unsigned long long)n, values[0], values[1]);
    }];
    return YES;
}
// CONTACT_RAYS_END
OBJC
