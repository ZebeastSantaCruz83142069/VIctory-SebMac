#!/bin/sh
# Exercise the Standard MetalFX path with synthetic cutouts under rapid
# pans. For each of six output frames, integrate 8x8 samples in linear
# light per output pixel and compare in display-code units. The temporal
# score measures changes in that error, not changes in the moving scene.
# No game files or captures. Run on an idle M1 Max with macOS 15 or later.
set -eu
umask 077
[ "$#" -eq 0 ] || { echo "usage: sh upscale-cutouts.sh" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
unset TRAIL_ALONE TRAIL_LIGHT TRAIL_JITTER VICTORY_METAL_AB VICTORY_METAL_TOUR
src="$here/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
 sh "$here/bridge-body.sh" core
 echo '#include <assert.h>'
 echo '#include <math.h>'
 sed -n '/^#define HEADER(k,n)/,/^\/\/ The closest tap owns/p' "$here/upscale-trail.sh" | sed '$d'
 cat <<'LEAF'

static inline float wrap_(float x, float w) { return x - w*floorf(x/w); }
static inline float displacement_(int d, float n) {
    switch(d) {
        case 1: return -7.35f*n;
        case 2: return 29.65f*n;
        case 3: return 3.50f*n;
        case 4: return 61.21f*n;
        case 5: return 19.1f*n;
        case 6: return 0.f;
        case 7: return .17f*n;
        case 8: return 33.67f * (n<=18 ? n : 36-n);
        case 9: return -14.488f*n;
        case 10:return 43.375f*n;
        default:return 13.6f*n;
    }
}
static inline int leaf(uint32_t seed, float x, float y, float size) {
    // A scatter of elliptical leaves with a narrow stem, no image inputs.
    x/=size; y/=size;
    float u=x+0.21f*y, v=y-0.28f*x;
    int i=(int)floorf(u), j=(int)floorf(v);
    unsigned r=(uint32_t)i*0x93f31f97u ^ (uint32_t)j*0x96b723bdu ^ seed;
    r ^= r>>17; r*=0x7feb352d; r ^= r>>16;
    float a=u-floorf(u)-0.41f-0.18f*(r & 255u)/255.f;
    float b=v-floorf(v)-0.38f-0.24f*((r>>8)&255u)/255.f;
    b+=(r>>23&1 ? 0.48f:-0.48f)*a;
    float t=wrap_(0.7f*x+0.22f*y,8);
    if(t<.17f) return 2;
    return (r>>16&7u)>0 && 4.25f*a*a+14.5f*b*b<1.f;
}
static inline float sample_(int d,float n,float x,float y,float *z,float *vx,float *vy){
    float delta=displacement_(d,n),past=displacement_(d,n-1);
    float slideY=(d==9?.52f:d==4?.128f:-.039f);
    float xf=x+delta,yf=y+slideY*delta;
    float dx=delta-past, dy=slideY*dx;
    *vx=dx;*vy=dy;
    int near=d==5, weather=d==9;
    // A parked 6 m post against the moving pattern, and a full depth plane.
    if (d==8 && x>631 && x<648){ *z=.017f; *vx=*vy=0; return .018f;}
    if (d==11 || d==12) {
        // Moving lamps, both sustained and pulsed. Bright core fades to sky.
        float u=wrap_(xf+.2f*yf,31),v=wrap_(yf-.177f*xf,21);
        if ((u-12)*(u-12)+(v-9)*(v-9)<7 || (u>11.7f && u<12.3f && v>8)) {
            *z=.0012f;
            return (v<12 && (d==11||((int)n)%2))?.95f:.04f;
        }
        *z=0; return .01f;
    }
    if (d==13) {
        // Tight cropped link fence close to the fade boundary.
        if(wrap_(xf+.48f*yf,5.f)<.72f){*z=.0023f;return .026f;}
        *z=.00022f;*vx=dx*.963f;*vy=dy*.963f;
        return wrap_(x+.963f*delta+.13f*y,21)<10?.022f:.64f;
    }
    if (d==14) {
        // Unreliable motion outside the foreground.
        if (wrap_(xf+.38f*yf,18)<6.f) {*z=.0012f;return .58f;}
        *z=.0002f;*vx=*vy=65504;return .03f;
    }
    if (d==15) {
        // A yawing distant branch with an inaccurate depth sample.
        if (wrap_(xf+.48f*yf,5.f)<.72f){*z=.0014f;return .04f;}
        *z=0; *vx=*vy=65504;
        return .85f;
    }
    if (d==16) {
        // Abrupt reveal: for one frame the distant car is gone.
        if (n!=21 && wrap_(xf,64)>24 && wrap_(yf,54)>28) {*z=.0012f;return .92f;}
        *z=0;return .021f;
    }
    if (d==17) {
        // A lamp against an oppositely moving wall.
        if (wrap_(xf,22)<3) {*z=.0015f;return .85f;}
        *z=.00025f;*vx=-dx;*vy=-dy;return .03f;
    }
    if (d==10) {*z=.0014f;return wrap_(xf+.139f*yf,7)<3?.86f:.02f;}
    int hit=leaf(0x3f290277u,xf,yf,d==1?4.25f:d==3?6.1f:d==9?2.65f:3.2f);
    if(hit){
        *z=near?.014f:.0016f;
        float c=hit==2?.018f:.046f;
        return weather?c*.18f:c;
    }
    if (d==2||d==3||d==5||d==9) {
        *z=.00031f;
        float rate=d==3?.3f:d==2?.987f:d==9?.6f:1;
        *vx=dx*rate; *vy=dy*rate;
        return wrap_(x+delta*rate+.23f*(y+slideY*delta*rate),26)<11 ? (weather?.14f:.89f) : (weather?.009f:.28f);
    }
    *z=0;
    if (d==4) *vx=*vy=65504;
    return .84f;
}
static void draw_(int d,int n,__fp16 *px_,__fp16 *mv_,float *zs_,float *js_) {
    const float jx=js_[0], jy=js_[1];
    dispatch_apply(H,dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^(size_t y){
        for(int x=0;x<W;x++){
            size_t i=y*W+x;
            float vx=0,vy=0,z=0;
            float c_=(x<370 || x>=910 || y<220 || y>=500)?.44f:sample_(d,n,x+.5f-jx,y+.5f-jy,&z,&vx,&vy);
            px_[4*i+0]=px_[4*i+1]=px_[4*i+2]=(__fp16)c_; px_[4*i+3]=1;
            mv_[2*i+0]=(__fp16)vx; mv_[2*i+1]=(__fp16)vy;zs_[i]=z;
        }
    });
}
static void evaluate_(int d,int first,const __fp16 *results) {
    enum { X0=820,Y0=477,SW=280,SH=126,K=8 };
    int out30=0,bright=0,dark=0,ticks=0,overshoot=0;
    double absErr=0,sse=0,tv=0,mean=0,ref=0,ref2=0,agreement=0,tc=0,ta=0,bias=0;
    static float truth[SW*SH], img[SW*SH], prior[SW*SH];
    int length=SH*SW; int bins[257]={0};
    for(int f=0;f<SCORED;f++) {
        int n=first+f;
        dispatch_apply(SH,dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^(size_t iy){
            for(int ix=0;ix<SW;ix++){
                float sum=0;
                for(int yy=0;yy<K;yy++)for(int xx=0;xx<K;xx++){
                    float vx,vy,z;
                    float a=sample_(d,n,(ix+X0+(xx+.5f)/K)*W/OW,(iy+Y0+(yy+.5f)/K)*H/OH,&z,&vx,&vy);
                    sum+=a;
                }
                int i=iy*SW+ix;
                // Integrate linear light across the footprint before encoding.
                truth[i]=255.f*powf(sum/(K*K),1/2.2f);
                float a=(float)results[((f*OH+iy+Y0)*OW+X0+ix)*4+1];
                assert(isfinite(a));
                img[i]=255.f*powf(fmaxf(0,fminf(a,1)),1/2.2f);
            }
        });
        for(int iy=0;iy<SH;iy++)for(int ix=0;ix<SW;ix++){
            int i=iy*SW+ix;
            double a=img[i], b=truth[i], e=a-b;
            mean+=a;ref+=b;ref2+=b*b;agreement+=a*b;
            bias+=e;absErr+=fabs(e);sse+=e*e;bins[(int)fabs(e)]++;
            out30+=fabs(e)>30;bright+=e>50;dark+=e< -50;overshoot+=a>=248;
            if(ix>0) {tc+=fabs(truth[i-1]-b);ta+=fabs(img[i-1]-a);}
            if(f>0){tv+=fabs(e-prior[i]);ticks++;}
            prior[i]=e;
        }
    }
    int count=length*SCORED,tot=0,p95=0;while(tot<count*.95 && p95<=255)tot+=bins[p95++];
    double fit=(agreement-mean*ref/count)/(ref2-ref*ref/count);
    printf("scene=%d n=%d mae=%.4f rmse=%.4f bias=%.4f p95=%d shimmer=%.4f err30=%d bright50=%d dark50=%d clip=%d contrast=%.4f edges=%.4f\n",d,count,absErr/count,sqrt(sse/count),bias/count,p95-1,tv/ticks,out30,bright,dark,overshoot,fit,ta/tc);
}

LEAF
 sed -n '/^int main(int argc, char \*\*argv)/,/^    const int frames = trail_frames/p' "$here/upscale-trail.sh" | sed -e '$d' -e '/return react_test()/d'
 cat <<'LEAF'
    const int frames=24;
    float j[2];
    restarted=0; last=0;
    for(int n=0;n<frames;n++) @autoreleasepool {
        j[0] = (float)(fmod(n * .2451223338 + .13,1)-.5);
        j[1] = (float)(fmod(n * .430159709 + .37,1)-.5);
        draw_(d,n,px,mv,(float *)zb.contents,j);
        v.f=j[0];c[4]=v.u;v.f=j[1];c[5]=v.u;
        through(n==0||alone);
        if (n<frames-SCORED) continue;
LEAF
 sed -n '/^        id<MTLCommandBuffer> b = \[own_queue commandBuffer\]/,/^    assert(!restarted);/p' "$here/upscale-trail.sh"
 cat <<'LEAF'
    evaluate_(d,frames-SCORED,(__fp16 *)rows.contents);
    return 0;
} }
LEAF
} > "$tmp/canopy.m"
sdk=$(sed -n '/| \/usr\/bin\/clang -arch x86_64 -mmacosx-version-min=15.0/,$p' "$src" | grep -oE '\-framework [A-Za-z]+|\-weak_framework [A-Za-z]+|-l[a-z0-9]+' | sort -u | tr '\n' ' ')
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wno-everything "$tmp/canopy.m" $sdk -framework Foundation -o "$tmp/run"
export TRAIL_SHARP=0.6 VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_METAL_SHARPEN_LIMIT=1 VICTORY_METAL_SHARPEN_TILE=1 VICTORY_METALFX_FAST_PACK=1 VICTORY_METAL_CACHE="$tmp" VICTORY_METAL_UPSCALER=metalfx
for control in 0 1; do
 export VICTORY_METALFX_REACTIVE=1 VICTORY_METALFX_FOLIAGE="$control"
 echo "Foliage $control"
 for d in 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17; do
    "$tmp/run" "$d" chase actual >"$tmp/row" 2>"$tmp/err" || { tail -8 "$tmp/err"; exit 2; }
    if grep -iE 'failed [1-9]|failed:|unavailable|refused the|did not build|fallback to plain' "$tmp/err"; then exit 2;fi
    grep -q 'VICTORY_METALFX_REACTIVE)' "$tmp/err" || { tail -6 "$tmp/err"; exit 2; }
    if [ "$control" = 1 ]; then
        grep -q 'VICTORY_METALFX_FOLIAGE)' "$tmp/err" || { tail -6 "$tmp/err"; exit 2; }
    elif grep -q 'VICTORY_METALFX_FOLIAGE)' "$tmp/err"; then
        exit 2
    fi
    cat "$tmp/row"
    grep '^scene=' "$tmp/row" >> "$tmp/arm$control"
 done
done
/usr/bin/python3 -IB - "$tmp/arm0" "$tmp/arm1" <<'PY'
import math, sys
from pathlib import Path

def scores(path):
    rows = [dict(field.split("=") for field in line.split()) for line in Path(path).read_text().splitlines()]
    result = [{key:float(value) for key,value in row.items()} for row in rows]
    assert len(result)==18
    for i,row in enumerate(result):
        assert row["scene"]==i and row["n"]==211680 and all(map(math.isfinite,row.values()))
    return result

old, new = map(scores, sys.argv[1:])
for i,(a,b) in enumerate(zip(old,new)):
    if i in (0,1,2,3,4,8):
        # Day, slow yaw, layered trees, parallax, fast sky motion, hard reversal.
        assert b["mae"] < a["mae"]*.985 and b["shimmer"] < a["shimmer"]*.985, i
        assert b["contrast"] >= a["contrast"] and b["p95"] <= a["p95"], i
        assert all(b[k] < a[k] for k in ("bright50","dark50","err30")), i
    elif i in (11,12,16):
        # Glowing and pulsing lights, sudden changes in coverage.
        assert b["mae"] <= a["mae"]+.005 and b["shimmer"] <= a["shimmer"]+.005, i
        assert b["contrast"] >= a["contrast"]-.001 and b["clip"] <= a["clip"], i
    else:
        # Close range, parked, slow movement, coplanar pattern,
        # fences and uncertain background motion.
        assert b==a, i
print("18 MetalFX cutout and motion checks passed")
PY
