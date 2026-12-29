#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Synthetic wire motion. Use the shipping generator, camera fit and sparse corrections.
# Omit arguments for all scenes, or name one (stopped, forward4, forward12,
# forward24, retreat24, pitch12, pitch24, turn18, counter6, pole24, sweep24, pale24, reverse24).
# Fail if a ranked sweep edits the foreground or an invisible strand alters the sky.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd)
src="$here/../metal-bridge.sh"
helper="$here/fg-motion.sh"
test -f "$src" && test -f "$helper"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <math.h>
#include <string.h>
OBJC
# Extract the same MSL and dispatcher used on the title queue.
sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
sed -n '/^static id<MTLTexture> texture(/,/^}/p
        /^enum { DW = 1280, DH = 720, OW = 1920, OH = 1080, KEYW = /p
        /^enum { GX = (DW+7)/p
        /^struct shot {/p' "$helper"
echo 'static const float NEARP = .15f, FARP = 10000.0f;'
sed -n '/^struct maker {/,/^\/\/ Mean difference to the picture/p' "$helper"
cat <<'OBJC'
enum { A=1, MID=2, B=3, N=3, PLAIN=0, WIRED=1 };
static const float focal = OW/(2.0f*.7f);
static const uint8_t sky[] = {166,188,218};
struct Line { float y, slope, thick; };
static const struct Line lines[N] = {{134,.030f,.5f}, {224,-.033f,1}, {314,.024f,1.5f}};
struct Scene { const char *name; float forward, pitch; int pole; };
static const struct Scene scenes[] = {
    {"stopped",0,0,0}, {"forward4",4,0,0}, {"forward12",12,0,0}, {"forward24",24,0,0},
    {"turn18",12,6,0}, {"counter6",12,-6,0}, {"retreat24",-24,0,0}, {"pitch12",0,12,0}, {"pitch24",0,24,0}, {"pole24",24,0,1},
    {"sweep24",24,0,2}, {"pale24",24,0,3}, {"reverse24",-24,0,2}
};
struct View { float z, cs, sn, time; };
static struct View view(struct Scene s, float t) {
    const float ratio = 316.0f/focal;
    const float p = t*s.pitch/(focal*(1+ratio*ratio));
    return (struct View){ t*s.forward*16.0f/316.0f, cosf(p), sinf(p), t };
}
struct Cable { float y, slope, size, z; };
// Y = slope*X + intercept at fixed world Z. One frame of forward
// motion is calibrated to move all three centers equally, to first order.
// The center cable is 16 m away. Unlike translation, pitch also moves the sky.
static struct Cable cable(int j, struct View v) {
    struct Line l = lines[j];
    const float z = 16.0f*(OH*.5f-l.y)/316.0f;
    const float b = (l.y-OH*.5f)*z/focal, dz = z-v.z, f = b/dz;
    const float denom = v.cs + v.sn*f;
    return (struct Cable){ OH*.5f + focal*(v.cs*f - v.sn)/denom,
        l.slope/denom, l.thick*z/dz, dz };
}
static inline float height(struct Cable l, float x) { return l.y + l.slope*(x-OW*.5f); }
struct Hit { float z; int r,g,b; float xStep; };
// World-space vertical strips at Z=7.5 m, in front of every cable.
// Midpoint coordinates, widths and speeds are in pixels at that distance.
// Three strips move independently of the camera. Two are world-fixed.
// Deliberately phase the edges differently on the 720p and 1080p grids.
struct Strip { float x, width, velocity; };
static const struct Strip strips[]={
    {-329.20f,1.75f,0}, {-112.35f,3.50f,-17.5f}, {1.50f,5.25f,25.25f},
    {157.70f,2.25f,13.5f}, {342.50f,4.50f,0}
};
enum { STRIPS=sizeof strips/sizeof *strips };
static inline float stripCenter(struct Strip r,struct View v) {
    return OW*.5f+(r.x+v.time*r.velocity)*7.5f/(7.5f-v.z);
}
static inline float stripRadius(struct Strip r,struct View v) {
    return .5f*r.width*7.5f/(7.5f-v.z);
}

// x and y in focal lengths. Ray = (x, y*cs+sn, cs-y*sn).
// This scene includes geometry with varied depths for the camera estimator.
// A centered pole sits closer to the camera than any of the cables.
static inline struct Hit scene(float x, float y, struct View v, int pole) {
    const float dy=y*v.cs+v.sn, dz=v.cs-y*v.sn;
    struct Hit h={0,sky[0],sky[1],sky[2]};
    float z=(86.0f-v.z)/dz;
    if (dy*z > -7.5f) {
        const int pane = ((int)floorf(fabsf(x*z)*.8f) ^ (int)floorf((dy*z+8)*.8f))&1;
        h=(struct Hit){z, 109+pane*23,122+pane*16,136+pane*18};
    }
    if (dy>.0001f && (z=1.6f/dy)>0 && (!h.z || z<h.z)) {
        const float X=x*z, Z=v.z+dz*z;
        int paint=fabsf(X+.6f)<.06f || (fabsf(X-1.8f)<.08f && fmodf(Z,7)<3);
        int t=paint ? 164 : 73+(((int)floorf(X*3)^(int)floorf(Z*1.4f))&1)*12;
        h=(struct Hit){z,t,t+3,t+4};
    }
    if (fabsf(x)>.01f && (z=6.0f/fabsf(x))>0 && (!h.z || z<h.z) && dy*z > -1.3f) {
        int t=120+(((int)floorf((v.z+dz*z)*.25f))&1)*18;
        h=(struct Hit){z,t,t-15,t-25};
    }
    if (pole==1) {
        z=(7.5f-v.z)/dz;
        if (fabsf(z*x)<104*7.5f/focal && (!h.z || z<h.z)) h=(struct Hit){z,86,82,78};
    }
    if (pole>=2) {
        z=(7.5f-v.z)/dz;
        const float local=x*z*focal/7.5f;
        for (int j=0;j<STRIPS;++j) {
            struct Strip r=strips[j];
            if (fabsf(local-r.x-v.time*r.velocity)>=.5f*r.width || (h.z && z>=h.z)) continue;
            // Both dark material and a bright, sky-colored material can
            // resemble the luminance of a wire or its two blurred ends.
            const int shade=pole==2 ? 68 : 8;
            h=(struct Hit){z,sky[0]-shade,sky[1]-shade,sky[2]-shade,r.velocity*7.5f/focal};
        }
    }
    return h;
}
static MTLSamplePosition pos[4];
static uint8_t color[5][3];
// Analytic four-sample line coverage. Approximate the compositor's
// Reinhard-space darkening in SDR. No cable in the depth or vector texture.
static void prepare_color(id<MTLDevice> dev) {
    [dev getDefaultSamplePositions:pos count:4];
    for (int i=0; i<=4; ++i) for (int c=0; c<3; ++c) {
        const float x=powf(sky[c]/255.0f,2.2f), target=fminf(.05f,.2f*x/(1.0f-x));
        const float v=x+.85f*.25f*i*(target/(1.0f+target)-x);
        color[i][c]=(uint8_t)lroundf(255*powf(v,1.0f/2.2f));
        if (!i) assert(color[i][c]==sky[c]);
    }
}
struct Frame { id<MTLBuffer> layer; struct shot shot[2]; uint8_t *cpu[2]; struct View eye; };
static struct Frame frame(id<MTLDevice> dev, struct Scene cfg, float at, BOOL mid) {
    const struct View now=view(cfg,at), prior=view(cfg,at-1);
    uint8_t *p=malloc(4*OW*OH), *o=malloc(4*OW*OH);
    assert(p && o);
    struct Frame f={0}; f.cpu[0]=p; f.cpu[1]=o; f.eye=now;
    // Output-size image with and without cable color, both using identical geometry.
    dispatch_apply(OH,dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^(size_t yy) {
        float y=(yy+.5f-OH*.5f)/focal;
        for (int x=0;x<OW;++x) {
            const struct Hit h=scene((x+.5f-OW*.5f)/focal,y,now,cfg.pole);
            int i=4*(x+yy*OW); p[i]=h.r; p[i+1]=h.g; p[i+2]=h.b; p[i+3]=255;
        }
    });
    memcpy(o,p,4*OW*OH);
    f.layer=[dev newBufferWithLength:4*OW*OH options:MTLResourceStorageModeShared];
    assert(f.layer);
    struct WR { __fp16 depth; uint16_t coverage; } *metadata=f.layer.contents; memset(metadata,0,4*OW*OH);
    for (int j=0;j<N;++j) {
        struct Cable line=cable(j,now);
        for (int x=0;x<OW;++x) {
            const float center=height(line,x+.5f);
            for (int y=(int)floorf(center)-3;y<=(int)floorf(center)+3;++y) {
                assert(y>=0 && y<OH);
                const int i=4*(y*OW+x);
                // Restrict the overlay to open sky. Poles stay unmodified.
                if (memcmp(p+i,sky,3)) continue;
                int count=0, mask=0;
                for (int k=0;k<4;++k) {
                    const float yy=y+pos[k].y;
                    const float scale=now.cs-now.sn*((yy-OH*.5f)/focal);
                    // Solve the projection for the two physical edges of the line.
                    const float dw=lines[j].y-OH*.5f;
                    const float b=dw*(16.0f*(-dw)/316.0f)/focal;
                    const float projected=line.size*scale/(now.cs+now.sn*b/line.z);
                    if(fabsf(yy-height(line,x+pos[k].x))<=.5f*projected){ ++count; mask|=1<<k; }
                }
                memcpy(o+i,color[count],3);
                if(count) {
                    const float z=line.z/(now.cs-now.sn*((y+.5f-OH*.5f)/focal));
                    metadata[i/4].depth=NEARP*(FARP-z)/(z*(FARP-NEARP));
                    metadata[i/4].coverage=(mask<<12)|(uint16_t)lroundf(.85f*.25f*count*4095.0f);
                }
            }
        }
    }
    if (mid) return f;
    float *d=malloc(4*DW*DH);
    __fp16 (*mv)[2]=malloc(sizeof *mv *DW*DH);
    assert(d && mv);
    dispatch_apply(DH,dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^(size_t yy) {
        const float y=(yy+.5f-DH*.5f)/(focal*DW/OW);
        for (int x=0;x<DW;++x) {
            const int i=x+yy*DW;
            const float u=(x+.5f-DW*.5f)/(focal*DW/OW);
            const struct Hit h=scene(u,y,now,cfg.pole);
            const float z=h.z ? h.z : 1.0f;
            d[i]=h.z ? NEARP*(FARP-z)/(z*(FARP-NEARP)) : 0.0f;
            const float X=u*z-h.xStep, Y=(y*now.cs+now.sn)*z;
            const float Z=(now.cs-y*now.sn)*z+(h.z ? now.z-prior.z : 0.0f);
            const float pz=Z*prior.cs+Y*prior.sn, py=Y*prior.cs-Z*prior.sn;
            mv[i][0]=(X/pz-u)*(focal*DW/OW);
            mv[i][1]=(py/pz-y)*(focal*DW/OW);
        }
    });
    id<MTLTexture> depth=texture(dev,DW,DH,MTLPixelFormatR32Float,d,4);
    id<MTLTexture> motion=texture(dev,DW,DH,MTLPixelFormatRG16Float,mv,4);
    free(d);free(mv);
    for (int c=0;c<2;++c) f.shot[c]=(struct shot){texture(dev,OW,OH,MTLPixelFormatRGBA8Unorm,f.cpu[c],4),depth,motion};
    return f;
}
static inline float dark(const uint8_t *base,const uint8_t *with,int i) {
    return ((int)base[i]+2*(int)base[i+1]+(int)base[i+2]-(int)with[i]-2*(int)with[i+1]-(int)with[i+2])*.25f;
}
static inline float truth(struct Frame *f,int i) { return dark(f->cpu[0],f->cpu[1],i); }
static void score(struct Scene cfg,struct Frame *f,const uint8_t *base,const uint8_t *with, BOOL corrected) {
    for (int l=0;l<N;++l) {
        double target=0, aligned=0, old=0, elsewhere=0, tails=0, l1=0;
        double trueD=0, gotD=0, energy=0, oldAvailable=0, poleSum=0;
        int poleN=0, polePeak=0, columns=0;
        const struct Cable line=cable(l,f[MID].eye);
        for (int x=460;x<1460;++x) {
            const int inPole=cfg.pole && abs(x-OW/2)<62;
            // Exclude the entire sweep of the edges of the occluder.
            if (cfg.pole && !inPole && abs(x-OW/2)<160) continue;
            const float y0=height(line,x+.5f);
            int lo=(int)floorf(y0)-21, hi=lo+43;
            float column=0;
            for (int y=lo;y<hi;++y) {
                const int i=4*(y*OW+x);
                if (inPole) {
                    // All inputs are hidden at the same location and carry
                    // the same color. Any signal here is spread by MVFG.
                    for (int t=0;t<4;++t) {
                        assert(!memcmp(f[t].cpu[0]+i,f[t].cpu[1]+i,4));
                        assert(f[t].cpu[0][i]==86);
                    }
                    for (int j=0;j<3;++j) {
                        int v=abs(base[i+j]-with[i+j]); polePeak=MAX(polePeak,v); poleSum+=v; ++poleN;
                    }
                    continue;
                }
                for (int t=0;t<4;++t) assert(!memcmp(f[t].cpu[0]+i,sky,3));
                // Reject intersecting scoring regions, including any cable
                // endpoints that could contaminate a neighbor's window.
                for (int t=A;t<=B;++t) for (int other=0;other<N;++other)
                    if (other!=l) assert(fabsf(y+.5f-height(cable(other,f[t].eye),x+.5f))>2);
                const float want=truth(&f[MID],i);
                const float actual=dark(base,with,i), signal=fmaxf(actual,0);
                const float endpoints=fmaxf(truth(&f[A],i),truth(&f[B],i));
                const float d=fabsf(y+.5f-y0);
                target+=want; column+=want; aligned+=fminf(signal,want);
                trueD+=d*want; gotD+=d*signal; energy+=signal;
                l1+=fabsf(actual-want);
                if (!want && endpoints>0) { old+=signal; oldAvailable+=endpoints; }
                if (!want && endpoints==0) {
                    elsewhere+=signal;
                    if (d>1.0f+.5f*line.size) tails+=signal;
                }
            }
            if (!inPole) { assert(column>0); columns++; }
        }
        assert(columns>=675 && target>0 && (!cfg.pole || poleN));
        const float travel=height(cable(l,f[B].eye),OW*.5f)-height(cable(l,f[A].eye),OW*.5f);
        if (fabsf(travel)>2) assert(oldAvailable>target*.5);
        printf("  width=%.1f shift=%+.2fpx columns=%d midpoint=%.2f%% endpoints=%.2f%% outside=%.2f%% L1=%.2f%% mass=%.2f%% distance=%.3fpx oracle=%.3fpx",
            lines[l].thick,travel,columns,100*aligned/target,100*old/target,100*elsewhere/target,
            100*l1/target,100*energy/target,energy>0 ? gotD/energy : -1.0,trueD/target);
        printf(" tails=%.2f%%",100*tails/target);
        if (poleN) printf(" blocked_delta_mean=%.4f peak=%d",poleSum/poleN,polePeak);
        if (corrected && cfg.forward != 0) {
            assert(polePeak == 0);
            assert(aligned > .80*target && old < .05*target && tails < .05*target);
            assert(l1 < .32*target && energy>.88*target && energy<1.12*target);
        }
        printf("\n");
    }
}
// Score the whole band, including all moving edges. Physical coverage
// comes from a fresh midpoint render, never the fitted camera, tile list,
// or synthetic interpolator. At native centers the strips are opaque.
// For completeness split their one-pixel rim from the covered core.
enum Region { CORE, RIM, SWEPT, STRAND, ENDPOINT, CLEAR, REGIONS };
static enum Region region(struct Frame *f,int x,int i) {
    const float px=x+.5f;
    int covered=0, inside=0, swept=0;
    for(int j=0;j<STRIPS;j++) {
        struct Strip r=strips[j];
        const float inset=.5f*r.width-fabsf(px-OW*.5f-r.x);
        covered |= inset>0;
        inside |= inset>=1;
        const float ax=stripCenter(r,f[A].eye), bx=stripCenter(r,f[B].eye);
        const float ar=stripRadius(r,f[A].eye), br=stripRadius(r,f[B].eye);
        swept |= px>=fminf(ax-ar,bx-br)-1 && px<=fmaxf(ax+ar,bx+br)+1;
    }
    assert(covered==(memcmp(f[MID].cpu[PLAIN]+i,sky,3)!=0));
    if(covered) return inside?CORE:RIM;
    if(swept) return SWEPT;
    if(truth(&f[MID],i)>0) return STRAND;
    if(truth(&f[A],i)>0 || truth(&f[B],i)>0) return ENDPOINT;
    return CLEAR;
}
struct Stats {
    unsigned n, changed, probe, exposed, peak, probePeak;
    double target, old, offMass, onMass, offAligned, onAligned;
    double offErr, onErr, offRGB, onRGB, brighter, darker;
};
static void sweep_score(struct Frame *f, const uint8_t *base, const uint8_t *off,
                        const uint8_t *on, const uint8_t *probe, BOOL ranked) {
    struct Stats regions[REGIONS]={0};
    const char *label[]={"pole.core","pole.rim","swept","wire","endpoint","sky"};
    for(int j=0;j<N;j++) {
        const struct Cable line=cable(j,f[MID].eye);
        for(int x=460;x<1460;x++) {
            const int center=(int)floorf(height(line,x+.5f));
            for(int y=center-21;y<=center+21;y++) {
                const int i=4*(y*OW+x);
                const enum Region r=region(f,x,i);
                struct Stats *s=&regions[r];
                const uint8_t *oracle=f[MID].cpu[WIRED];
                const float want=truth(&f[MID],i);
                const float old=fmaxf(truth(&f[A],i),truth(&f[B],i));
                const float a=dark(base,off,i), b=dark(base,on,i);
                s->n++; s->target+=want; s->old+=old;
                s->offMass+=fmaxf(a,0); s->onMass+=fmaxf(b,0);
                s->offAligned+=fminf(want,fmaxf(a,0));
                s->onAligned+=fminf(want,fmaxf(b,0));
                s->offErr+=fabsf(a-want); s->onErr+=fabsf(b-want);
                s->brighter+=fmaxf(a-b,0); s->darker+=fmaxf(b-a,0);
                unsigned peak=0, probePeak=0;
                for(int c=i;c<i+3;c++) {
                    peak=MAX(peak,(unsigned)abs(on[c]-off[c]));
                    s->offRGB+=abs(off[c]-oracle[c]);
                    s->onRGB+=abs(on[c]-oracle[c]);
                    if(r==CORE || r==RIM) probePeak=MAX(probePeak,(unsigned)abs(probe[c]-oracle[c]));
                }
                s->peak=MAX(s->peak,peak); s->changed+=peak>0;
                s->probePeak=MAX(s->probePeak,probePeak); s->probe+=probePeak>0;
                if(r==CORE || r==RIM) {
                    assert(!want);
                    if(!memcmp(f[A].cpu[PLAIN]+i,sky,3) && !memcmp(f[B].cpu[PLAIN]+i,sky,3) && old>0) ++s->exposed;
                }
            }
        }
    }
    puts(" OFF -> ON RGB mean absolute error vs independent midpoint, signal vs paired no-wire MVFG in luma units.");
    for(int r=0;r<REGIONS;r++) {
        const struct Stats *s=&regions[r]; assert(s->n);
        printf("  %s n=%u changed=%u peak=%u RGB=%.4f->%.4f signal_L1=%.1f->%.1f mass=%.1f->%.1f target=%.1f old=%.1f sum_brighter=%.1f sum_darker=%.1f",
               label[r],s->n,s->changed,s->peak,s->offRGB/(3*s->n),s->onRGB/(3*s->n),
               s->offErr,s->onErr,s->offMass,s->onMass,s->target,s->old,s->brighter,s->darker);
        if(s->target) printf(" coverage=%.2f%%->%.2f%%",100*s->offAligned/s->target,100*s->onAligned/s->target);
        if(r==CORE || r==RIM) printf(" both_open_old=%u oracle_pole_changed=%u peak=%u",s->exposed,s->probe,s->probePeak);
        puts("");
    }
    const struct Stats *wire=&regions[STRAND], *ends=&regions[ENDPOINT];
    const unsigned touched=regions[CORE].changed+regions[RIM].changed;
    const unsigned damage=regions[CORE].probe+regions[RIM].probe;
    assert(regions[CORE].exposed && regions[RIM].exposed && wire->target>0 && ends->old>0);
    const BOOL pass=!touched && !damage && wire->onAligned>.8*wire->target &&
                    ends->onMass<.05*wire->target && wire->onErr<wire->offErr && ends->onErr<ends->offErr;
    printf("  sweep %s actual_foreground_edits=%u independent_foreground_edits=%u\n",
           pass?"PASS":"REVIEW",touched,damage); fflush(stdout);
    // Keep the control informative even when a correction under review
    // still fails. Require the hard gate for an acceptance run.
    if(ranked) assert(pass);
}
// Diagnostic consumer for the identical geometry/coverage oracle. The only
// per-fragment inputs added to the interpolation are physical reversed wire
// depth and the visible coverage. It cannot see the midpoint truth.
OBJC
sed -n '/^static const char \*WIRE_RESOLVE_SOURCE =/,/^    ".*";$/p
        /^static const char \*WIRE_TEMPORAL_SOURCE =/,/^    ".*";$/p
        /^\/\/ WIRE_TEMPORAL_BEGIN/,/^\/\/ WIRE_TEMPORAL_END/p' "$src"
cat <<'OBJC'
struct WM { struct fw_set pipes; id<MTLTexture> dst; };
static BOOL wire_ready(struct WM *wm,id<MTLDevice> dev) {
    if(!fw_build(&wm->pipes,dev,WIRE_RESOLVE_SOURCE,WIRE_TEMPORAL_SOURCE))return NO;
    wm->pipes.work=[dev newBufferWithLength:wm->pipes.work.length options:MTLResourceStorageModeShared];
    wm->pipes.active=[dev newBufferWithLength:wm->pipes.active.length options:MTLResourceStorageModeShared];
    MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:OW height:OH mipmapped:NO];
    d.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite; d.storageMode=MTLStorageModeShared;
    wm->dst=[dev newTextureWithDescriptor:d];
    return wm->pipes.work && wm->pipes.active && wm->dst;
}
static void wire_run(struct WM *wm, struct maker *m, struct Frame *f, const uint8_t *original, uint8_t *res, BOOL unchanged, BOOL probe) {
    struct fw_params s={OW,OH,DW,DH,FARP,NEARP,FG_CUT_PCT,513,wm->pipes.ranks,FW_LIMIT};
    const NSUInteger tiles=((OW+7)/8)*((OH+3)/4);
    MTLRegion all=MTLRegionMake2D(0,0,OW,OH);
    uint32_t *key=m->keys.contents;
    const uint32_t saved=key[2*DW*DH+2];
    int n=0;
    double ms=0., peak=0.;
    uint32_t *list=wm->pipes.active.contents, total=0;
    const uint16_t *rec=f[B].layer.contents;
    for(int i=0;i<OW*OH;i++) if(rec[2*i] && (rec[2*i+1]&4095u)>=12u) {
        assert(total<65536); list[++total]=(uint32_t)i;
    }
    for(int run=probe?9:-1;run<(probe?10:12);++run) @autoreleasepool {
        // Bad camera, depth cut and lack of corresponding wires each
        // leave the whole original output untouched.
        const BOOL control=run>=0 && run<=8;
        list[0]=(run==5 ? 0 : run==6 ? 65537 : total);
        // Also suppress work for a missing HUD (7) and HDR (8).
        s.flags=run==3 ? 513u|1024u : run==7 ? 1u : run==8 ? 515u : 513u;
        s.limit=run==4 ? 1 : FW_LIMIT;
        const uint32_t bits=key[4*DW*DH+4+36];
        if(run==0) key[4*DW*DH+4+36]=0;
        if(run==1) key[2*DW*DH+2]=0;
        const NSUInteger sideLength=4*OW*OH;
        id<MTLBuffer> a=run==2 ? [m->dev newBufferWithLength:sideLength options:MTLResourceStorageModeShared] : f[A].layer;
        assert(a);
        if(run==2) memset(a.contents,0,sideLength);
        [wm->dst replaceRegion:all mipmapLevel:0 withBytes:original bytesPerRow:OW*4];
        id<MTLCommandBuffer> command=[m->queue commandBuffer];
        id<MTLComputeCommandEncoder> c=[command computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
        fw_encode(c, &wm->pipes, s, m->keys, a, f[B].layer, f[A].shot[1].picture, f[B].shot[1].picture,
                  f[A].shot[1].depth, f[B].shot[1].depth, wm->dst);
        [c endEncoding];[command commit];[command waitUntilCompleted];
        key[2*DW*DH+2]=saved; key[4*DW*DH+4+36]=bits;
        if(command.status!=MTLCommandBufferStatusCompleted){NSLog(@"%@",command.error);abort();}
        const uint32_t count=*(const uint32_t*)wm->pipes.work.contents;
        assert(count<=tiles);
        if (run<0) continue;
        uint8_t *got=malloc(OW*OH*4);assert(got);
        [wm->dst getBytes:got bytesPerRow:OW*4 fromRegion:all mipmapLevel:0];
        if(control || unchanged) {
            if((run!=4 && count) || memcmp(got,original,OW*OH*4)) {
                fprintf(stderr,"Unexpected correction during control %d tiles=%u\n",run,count);
                abort();
            }
        }
        if(!control) {
            if(n==0) memcpy(res,got,4*OW*OH); else assert(!memcmp(res,got,4*OW*OH));
            const double t=1000*(command.GPUEndTime-command.GPUStartTime);
            ms+=t; peak=fmax(peak,t); ++n;
        }
        free(got);
    }
    if(probe) return;
    printf("corrected tiles=%u / %lu correction %.3f ms avg (%.3f max) over %d GPU commands, %u active pixels, controls and replay exact\n",
           *(const uint32_t*)wm->pipes.work.contents,(unsigned long)tiles,ms/n,peak,n,total);
}
// Exercise the actual write path, including zero-alpha RGB. The generator
// fixture renders RGBA8. Vary only its destination encoding for this check.
static void wire_formats(struct WM *wm,struct maker *m,struct Frame *f,
                         const uint8_t *original,const uint8_t *reference) {
    const MTLPixelFormat formats[]={MTLPixelFormatRGBA8Unorm,MTLPixelFormatBGRA8Unorm,MTLPixelFormatRGB10A2Unorm};
    id<MTLTexture> saved=wm->dst;
    uint32_t *src=malloc(OW*OH*4),*dst=malloc(OW*OH*4);
    assert(src && dst);
    for(int fmt=0;fmt<3;fmt++) @autoreleasepool {
        MTLTextureDescriptor *d=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:formats[fmt] width:OW height:OH mipmapped:NO];
        d.usage=MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite;
        d.storageMode=MTLStorageModeShared;
        wm->dst=[m->dev newTextureWithDescriptor:d];
        assert(wm->dst);
        for(unsigned i=0;i<OW*OH;i++) {
            const uint8_t *p=original+4*i;
            const uint32_t a=i*157u+(i/OW)*83u;
            if(fmt==2) {
                uint32_t r=(p[0]*1023+127)/255,g=(p[1]*1023+127)/255,b=(p[2]*1023+127)/255;
                src[i]=r|(g<<10)|(b<<20)|(a<<30);
            } else {
                src[i]=p[fmt?2:0]|(p[1]<<8)|(p[fmt?0:2]<<16)|(a<<24);
            }
        }
        wire_run(wm,m,f,(uint8_t*)src,(uint8_t*)dst,NO,YES);
        unsigned changed[4]={0};
        for(int i=0;i<OW*OH;i++) {
            unsigned a=src[i]>>30;
            assert(!((src[i]^dst[i])&(fmt==2?0xc0000000u:0xff000000u)));
            if(src[i]!=dst[i]) changed[a]++;
            if(fmt!=2) {
                const uint8_t *p=reference+4*i;
                const uint32_t rgb=p[fmt?2:0]|(p[1]<<8)|(p[fmt?0:2]<<16);
                assert((dst[i]&0xffffffu)==rgb);
            }
        }
        for(int j=0;j<4;j++) assert(changed[j]);
        printf("  SDR destination %lu alpha preserved across %u changed pixels\n",
               (unsigned long)formats[fmt],changed[0]+changed[1]+changed[2]+changed[3]);
    }
    wm->dst=saved;
    free(src); free(dst);
}
// A dark strand can have geometric coverage yet no visible color contrast
// after fading or tone mapping. Do not use the mere presence of metadata
// to flatten a generated sky. The two endpoints have slightly different
// exposures. Both are spatially uniform where the wires were drawn.
static void wire_invisible(struct WM *wm,struct maker *m,struct Frame *f) {
    id<MTLTexture> first=f[A].shot[WIRED].picture, last=f[B].shot[WIRED].picture;
    uint8_t *before=malloc(4*OW*OH),*after=malloc(4*OW*OH);
    assert(before && after);
    for(int side=A;side<=B;side+=2) {
        const uint8_t y=side==A?26:32;
        for(int i=0;i<4*OW*OH;i+=4) {
            before[i]=y; before[i+1]=y+4; before[i+2]=y+8; before[i+3]=255;
        }
        f[side].shot[WIRED].picture=texture(m->dev,OW,OH,MTLPixelFormatRGBA8Unorm,before,4);
    }
    // A local choice of either endpoint is valid. Position and depth
    // metadata, actual camera fit, and both real visibility grids remain.
    for(int i=0;i<OW*OH;i++) {
        const uint8_t y=((i%OW)/33+(i/OW)/17)&1 ? 26 : 32;
        before[4*i]=y; before[4*i+1]=y+4; before[4*i+2]=y+8;
    }
    wire_run(wm,m,f,before,after,NO,YES);
    uint32_t tiles=*(uint32_t *)wm->pipes.work.contents;
    assert(tiles>0 && tiles<=FW_LIMIT);
    unsigned changed=0,worst=0;
    for(int i=0;i<4*OW*OH;i+=4) {
        if(memcmp(before+i,after+i,4)) changed++;
        for(int c=i;c<i+4;c++) worst=MAX(worst,(unsigned)abs(before[c]-after[c]));
    }
    printf("  zero-contrast probe: %u active tiles, %u unrelated changes, peak %u\n",tiles,changed,worst);
    fflush(stdout);
    assert(!changed);
    f[A].shot[WIRED].picture=first; f[B].shot[WIRED].picture=last;
    free(before); free(after);
}
static void measure_pair(struct maker *m,struct WM *wm,struct Scene cfg) {
    struct Frame f[4];
    const float times[]={-1.5f,-.5f,0,.5f};
    for (int k=0;k<4;++k) f[k]=frame(m->dev,cfg,times[k],k==MID);
    uint8_t *result[2]={0};
    printf("%s",cfg.name); fflush(stdout);
    for (int n=0;n<2;++n) @autoreleasepool {
        m->now=0;
        for (int h=0;h<2;++h) {
            m->prior[h]=m->latest[h]=nil;
            memset(m->held[h].contents,0,m->held[h].length);
        }
        memset(m->keys.contents,0,m->keys.length);
        // Valid older pair first, then ordinary SDR with a separate overlay.
        uint8_t *warm=make(m,f[0].shot[n],f[A].shot[n],513u|1024u);
        assert(warm); free(warm);
        result[n]=make(m,f[A].shot[n],f[B].shot[n],513u);
        assert(result[n]);
        const uint32_t *keys=m->keys.contents;
        const uint32_t *cut=keys+2*DW*DH, *cam=keys+4*DW*DH+4;
        float zstep=0; memcpy(&zstep,cam+11,sizeof zstep);
        printf(" %s(camera=%u%u tz=%+.3f depth=%.1f%% cut=%u)",n?"wired":"plain",(cam[36]>>1)&1,cam[38]&1,
            zstep,100.0*cut[2]/fmax(cut[0],1),(unsigned)(cut[2]*100u<cut[0]*FG_CUT_PCT));
    }
    puts("");
    if(cfg.pole<2) score(cfg,f,result[0],result[1],NO);
    fflush(stdout);
    uint8_t *adjusted=malloc(4*OW*OH); assert(adjusted);
    wire_run(wm,m,f,result[1],adjusted,cfg.forward==0,NO);
    if(!strcmp(cfg.name,"forward24")) wire_formats(wm,m,f,result[1],adjusted);
    if(cfg.pole>=2) {
        // Also exercise the filter on a generated frame whose foreground
        // is already perfect. Only restore pole color, never the wire itself.
        // Reuse the actual fitted motion and endpoint depth, unchanged.
        uint8_t *known=malloc(4*OW*OH), *probe=malloc(4*OW*OH);
        assert(known && probe);
        memcpy(known,result[1],4*OW*OH);
        for(int i=0;i<OW*370*4;i+=4)
            if(memcmp(f[MID].cpu[PLAIN]+i,sky,3)) memcpy(known+i,f[MID].cpu[PLAIN]+i,4);
        wire_run(wm,m,f,known,probe,NO,YES);
        sweep_score(f,result[PLAIN],result[WIRED],adjusted,probe,wm->pipes.ranks!=0);
        free(known); free(probe);
    } else score(cfg,f,result[0],adjusted,wm->pipes.ranks != 0);
    fflush(stdout);
    if(!strcmp(cfg.name,"forward24")) wire_invisible(wm,m,f);
    free(adjusted);
    for (int n=0;n<2;++n) {
        free(result[n]);
        for (int t=0;t<4;++t) free(f[t].cpu[n]);
    }
}
int main(int argc,char **argv) { @autoreleasepool {
    assert(argc<=2);
    id<MTLDevice> dev=MTLCreateSystemDefaultDevice(); assert(dev);
    id<MTLCommandQueue> q=[dev newCommandQueue]; assert(q);
    struct maker m={0}; prepare_color(dev); if (!ready(&m,dev,q,YES)) return 2;
    m.keys=[dev newBufferWithLength:m.keys.length options:MTLResourceStorageModeShared]; assert(m.keys);
    puts("Synthetic post-upscale wire colors, 1280x720 scene motion and depth, 1920x1080 MVFG");
    puts("Darkness relative to the paired no-wire output, normalized by exact midpoint darkness.");
    puts("Midpoint = recovered oracle signal, endpoints = excess at old locations only.");
    puts("L1 is absolute signal error. Distance is mean vertical distance weighted by darkness (-1 if missing).");
    struct WM wm={0}; if(!wire_ready(&wm,dev))return 2;
    int count=0;
    for (size_t k=0;k<sizeof scenes/sizeof *scenes;++k) @autoreleasepool {
        if (argc>1 && strcmp(argv[1],scenes[k].name)) continue;
        measure_pair(&m,&wm,scenes[k]); ++count;
    }
    if (!count) { fprintf(stderr,"No matching synthetic scene\n"); return 2; }
    return 0;
} }
OBJC
} > "$tmp/track.m"
# Reuse the host-native fixture driver. It emits no images or frame dumps.
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/track.m" -o "$tmp/track"
"$tmp/track" "$@"
