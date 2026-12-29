#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# sh tools/macos/tests/upscale-edge.sh cyan slide r2
# EDGE_TAPS="2 4" EDGE_PACKED=1 sh tools/macos/tests/upscale-edge.sh red arc halton
# EDGE_CASES="cut exposure motion" sh tools/macos/tests/upscale-edge.sh cyan slide r2
# EDGE_CASES="stairs lock turn lamp" sh tools/macos/tests/upscale-edge.sh cyan slide r2
# EDGE_WIDTH=960 EDGE_TRUTH=16 EDGE_PACKED=1 sh tools/macos/tests/upscale-edge.sh cyan slide halton
# Exercise the four 1080p presets using widths 1280, 1152, 1024 or 960.
# EDGE_ROLL=-8 EDGE_PACKED=1 sh tools/macos/tests/upscale-edge.sh light arc halton
# EDGE_TRUTH=16 EDGE_ROLL=-3 EDGE_PACKED=1 sh tools/macos/tests/upscale-edge.sh cyan slide r2
# EDGE_TRUTH=16 additionally checks every changed pixel against a 16x16
# grid of independent rays. The original 2x2 grid can quantize a tilted lip
# to a coarse coverage fraction. Retain both scores and require both checks.
# EDGE_ROLL is a constant camera roll in degrees, from -20 to +20.
# dark, grey and light retain the same geometry but use achromatic paint.
# Shimmer tracks the nearest translated pixel. With roll the projected
# offsets can be fractional. Only compare the two arms in the same run.
# The last four controls use artificial depth transitions. Require every
# pixel to match the normal scaler, including the two-row staircase where
# two potential lower silhouettes could otherwise share a result.
# Compares the GPU result to the same scaler texture with only stock RCAS,
# then to four-sample independent truth. No captures, image output or game.
# "arc" reverses both axes. "bob" moves one output row/frame and can
# phase-lock to the jitter. No coverage is reported as inconclusive (2).
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src="$here/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mode=${1:-cyan}
path=${2:-slide}
phases=${3:-r2}
case "$mode" in stock|red|cyan|dark|grey|light) ;; *) exit 2 ;; esac
case "$path" in steady|slide|bob|arc) ;; *) exit 2 ;; esac
case "$phases" in r2|halton) ;; *) exit 2 ;; esac
python3 -IB - "$here" "$tmp" "$src" "$mode" "$path" "$phases" <<'PY'
from pathlib import Path
import sys, os, math
angle=float(os.environ.get('EDGE_ROLL','0'))
if not -20 <= angle <= 20: raise ValueError('EDGE_ROLL must be within ±20 degrees')
cs,sn=math.cos(math.radians(angle)), math.sin(math.radians(angle))
greys={'dark':.045, 'grey':.40, 'light':.89}
print('Camera roll',angle,'degrees')
here,tmp,base = map(Path,sys.argv[1:4])
mode,track,phase = sys.argv[4:]
def edit(s,a,b):
    if s.count(a)!=1: raise ValueError('fixture changed near '+a)
    return s.replace(a,b)
seat=(here/'fg-seat.sh').read_text()
if mode!='stock':
    # A raised rear fascia with the camera 1.75 m up and 8.6 m back.
    # Retain the original wheel positions, license plate, lights, geometry
    # of the road and shadow. Change only the driver's own body paint.
    seat=edit(seat,'far ? 2.6f : 2.1f','far ? 1.75f : 2.1f')
    seat=edit(seat,'far ? 0.15f : 0.0875f','0.0875f')
    seat=edit(seat,'0.95f, 0.28f, 2.1f','0.95f, i==0 ? 0.56f : 0.28f, 2.1f')
    paint='{0.93f,0.04f,0.02f}' if mode=='red' else '{0.02f,0.82f,0.93f}'
    if mode in greys: paint='{'+','.join([str(greys[mode])+'f']*3)+'}'
    seat=edit(seat,'{0.30f, 0.42f, 0.62f}',paint)
# Match the eye to the exact projected location of the lower rear edge.
# Do not shift the output or adjust vectors independently of geometry.
if track!='steady':
    low,baseH,lip = (0.15,2.6,.28) if mode=='stock' else (.0875,1.75,.56)
    seat=edit(seat,'    return (struct eye){ { m->car[0].x - back*sn + side*cs, -high,', f'''
    const float df=m->n-17.f;
    const float rear=back-2.1f, lip={lip}f, y0=high-lip;
    const float v=(y0-low*rear)/(rear+low*y0)+df*{1 if track=="bob" else 0}.0f*SL/(.5f*OW);
    const float h2=lip+rear*(v+low)/(1-v*low);
    const float side2=side-df*12.f*SL*(rear+low*(h2-lip))/((.5f*OW)*(1+low*low));
    return (struct eye){{ {{ m->car[0].x - back*sn + side2*cs, -h2,''')
if track=='arc':
    seat=edit(seat,'    const float df=m->n-17.f;', """    const int dxArc[]={-30,-20,0,20,30,20,0,-20};
    const int dyArc[]={0,2,4,2,0,-2,-4,-2};
    const int idx=((int)m->n+80)%8;
    const float df=dxArc[idx]/12.f;""")
    seat=edit(seat,'+df*0.0f*SL/', '+dyArc[idx]*SL/')
if angle:
    # Rotate the orthonormal basis, then restore the original down-vector
    # length. Thus depth, subpixel rays, truth and motion all see the roll.
    seat=edit(seat,'    return (struct eye){ { m->car[0].x','    struct eye rotated={ { m->car[0].x')
    seat=edit(seat,' 1 + low*low };',f""" 1 + low*low }};
    const float rc={cs:.12f}f, rs={sn:.12f}f, sq=sqrtf(rotated.n);
    for (int k=0;k<3;++k) {{
        const float r=rotated.right[k], d=rotated.down[k];
        rotated.right[k]=r*rc+d*(rs/sq);
        rotated.down[k]=d*rc-r*(rs*sq);
    }}
    return rotated;""")
(tmp/'seat.sh').write_text(seat)
s=(here/'upscale-trail.sh').read_text()
s=s[s.index('# 1. The scene'):s.index('VICTORY_METAL_CACHE="$tmp" "$tmp/t" 0 seat selftest')]
s=edit(s,'"$here/fg-seat.sh"','"$tmp/seat.sh"')
# Keep the CPU ray grid and GPU resources identical. Both translation
# units are generated in the fixture's existing temporary directory.
width=int(os.environ.get('EDGE_WIDTH','1280'))
if width not in (1280,1152,1024,960): raise ValueError('unsupported EDGE_WIDTH')
height=width*9//16
phases=int(8*(1920/width)**2) # FidelityFX phase_count, yielding 18, 22, 28, 32
print(f'Render={width}x{height} output=1920x1080 scale={1920/width:.4f} Halton period={phases}')
motion=edit((here/'fg-motion.sh').read_text(), 'DW = 1280, DH = 720, OW = 1920',
            f'DW = {width}, DH = {height}, OW = 1920')
(tmp/'motion.sh').write_text(motion)
s=s.replace('"$here/fg-motion.sh"','"$tmp/motion.sh"')
s=edit(s,'W = 1280, H = 720, OW = 1920',f'W = {width}, H = {height}, OW = 1920')
if 'HIDDEN_LAST' not in s:
    s=edit(s,'                hidden = g.id >= OWN;', '''                if (k==1 && (g.id==CABIN || g.id==OWN)) b |= 1u<<14;
                hidden = g.id >= OWN;''')
    s=edit(s,'        o[py*OW+px] = b;', '''        if (h.id==OWN || h.id==CABIN) b |= 1u<<15;
        o[py*OW+px] = b;''')
if phase=='halton':
    # Match the jitter period and sign to FidelityFX HLE at this scale.
    s=edit(s,'        pxs[n] = malloc(','''        for (int a=0;a<2;++a) {
            const int base=a+2; float v=-.5f, f=1;
            for (int i=n%HALTON_PERIOD+1;i>0;i/=base) { f/=base; v+=f*(i%base); }
            js2[n][a]=v;
        }
        pxs[n] = malloc('''.replace('HALTON_PERIOD',str(phases)))
s=edit(s,'    assert(!restarted);', f'''    const int tx={0 if track=="steady" else 12}, ty={1 if track=="bob" else 0};
    assert(!restarted);''')
s=edit(s,'    const int frames = trail_frames(d);','''    const int maskPitch=(W+255)&~255;
    id<MTLBuffer> masks=[device newBufferWithLength:SCORED*maskPitch*H options:MTLResourceStorageModeShared];
    assert(masks);
    const int frames = trail_frames(d);''')
s=edit(s,'        [e copyFromTexture:picture sourceSlice:', '''        if (!up_react || up_react.width!=W || up_react.height!=H) return 2;
        [e copyFromTexture:up_react sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0)
            sourceSize:MTLSizeMake(W,H,1) toBuffer:masks destinationOffset:(NSUInteger)(n-frames+SCORED)*maskPitch*H
            destinationBytesPerRow:maskPitch destinationBytesPerImage:maskPitch*H];
        [e copyFromTexture:picture sourceSlice:''')
s=edit(s,'    assert(!restarted);','''    assert(!restarted);
    struct stripe { long pixels,large,pairs; double mae,spill,jump,mask; } v5[3]={{0}};
    int16_t *prev5=calloc(OW*OH,sizeof *prev5);
    uint8_t *valid5=calloc(OW*OH,sizeof *valid5);
    const int polarity=getenv("PAINT_CYAN") ? -1 : 1;
    struct stripe span5[2]={{0}};
    long worse5[2]={0},better5[2]={0},changed5[2]={0};
    long total5=0;
    for (int y=0;y<H*SCORED;++y) for(int x=0;x<W;++x)
        total5+=((uint8_t*)masks.contents)[y*maskPitch+x];''')
s=edit(s,'            const double f = abs(2 * got[4*i+1]',r'''            // Centered under the painted panels, clear of wheels and plate.
            // Use the true material IDs and preceding projection, independent
            // of either mask. First two pixels of revealed road, then 3–6.
            if (y>OH/2 && abs(x-OW/2)>=62 && abs(x-OW/2)<116) {
                int band=-1;
                if (where[i]&(1u<<14)) {
                    for (int k=1;k<=6;++k) if (where[i-k*OW]&(1u<<15)) { band=k<=2 ? 0:1; break; }
                } else if ((where[i]&(1u<<15)) && ((where[i+OW]|where[i+2*OW])&(1u<<14))) band=2;
                if (band>=0) {
                    // Locate the last covered pixel. A step has at least
                    // one adjacent column where the true boundary differs.
                    int btm=i;
                    if (band==2) { if (where[i+OW]&(1u<<15)) btm+=OW; }
                    else while (!(where[btm]&(1u<<15))) btm-=OW;
                    const int step=!(where[btm-1]&where[btm+1]&(1u<<15)) ||
                        ((where[btm+OW-1]|where[btm+OW+1])&(1u<<15));
                    struct stripe *q5=&span5[step];
                    struct stripe *r5=&v5[band];
                    const int dr=got[4*i]-want[4*i], dg=got[4*i+1]-want[4*i+1], db=got[4*i+2]-want[4*i+2];
                    // Excess chroma toward the car on road and away on trim.
                    const int residual=(band==2?-1:1)*polarity*(2*dr-dg-db);
                    const int mx=(int)((x+.5f)*W/OW+js2[n][0]), my=(int)((y+.5f)*H/OH+js2[n][1]);
                    r5->mask+=((uint8_t*)masks.contents)[((n-frames+SCORED)*H+my)*maskPitch+mx];
                    r5->pixels++; r5->mae+=all/3.; r5->spill+=fmax(0,residual*.5); r5->large+=residual>48;
                    if (valid5[i]==(uint8_t)(band+1)) { r5->pairs++; r5->jump+=.5*abs(residual-prev5[i]); }
                    valid5[i]=(uint8_t)(band+1); prev5[i]=residual;
                } else valid5[i]=0;
            }
            const double f = abs(2 * got[4*i+1]''')
s=edit(s,'    printf("T\\t%s\\n", trail_name(d));',r'''    const char *bands[]={"revealed 1-2px","revealed 3-6px","painted edge"};
    printf("arm=%s total-mask=%ld\n",argv[3],total5);
    for (int i=0;i<3;++i) {
        struct stripe r=v5[i];
        if (!r.pixels || !r.pairs) { fprintf(stderr,"No coverage for %s\n",bands[i]); return 2; }
        printf("%-16s n=%ld mask=%7.3f rgbMAE=%7.3f spill=%7.3f >24=%6.2f%% shimmer=%7.3f\n",
            bands[i],r.pixels,r.mask/r.pixels,r.mae/r.pixels,r.spill/r.pixels,100.*r.large/r.pixels,r.jump/r.pairs);
    }
    return 0;
    printf("T\t%s\n", trail_name(d));''')
# Score the same narrow strips in the tracked view. Outside these strips,
# leave the reference fixture's scene-wide controls intact.
s=edit(s,'if (y>OH/2 && abs(x-OW/2)>=62 && abs(x-OW/2)<116) {','''const int posX=x-(n-17)*tx, posY=y-(n-17)*ty;
            if (y>OH/2 && y<OH-22 && abs(posX-OW/2)>=62 && abs(posX-OW/2)<116) {
                const int aligned=posY*OW+alignedX;''')
s=s.replace('valid5[i]','valid5[aligned]').replace('prev5[i]','prev5[aligned]')
s=edit(s,'    return 0;\n    printf("T\\t%s\\n", trail_name(d));','    printf("T\\t%s\\n", trail_name(d));')
# Read the same finished scaler texture for an independent, stock-sharpened
# reference. Both arms therefore have identical jitter phase, exposure and
# temporal history. No images or buffers are saved outside this process.
s=edit(s,'    picture = tex(MTLPixelFormatRGBA16Float, OW, OH,',r'''    const BOOL packed=getenv("EDGE_PACKED") && !strcmp(getenv("EDGE_PACKED"),"1");
    const int stride=packed ? 4:8;
    const MTLPixelFormat target=packed ? MTLPixelFormatR32Uint:MTLPixelFormatRGBA16Float;
    id<MTLTexture> control=tex(target,OW,OH,MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite);
    id<MTLBuffer> plain=[device newBufferWithLength:(NSUInteger)SCORED*OW*OH*8 options:MTLResourceStorageModeShared];
    const BOOL stair=!strcmp(argv[3],"stairs"), lockPhase=!strcmp(argv[3],"lock");
    const BOOL turn=!strcmp(argv[3],"turn"), lamp=!strcmp(argv[3],"lamp");
    const BOOL adversarial=stair || lockPhase || turn || lamp;
    const BOOL invalidate=!strcmp(argv[3],"motion"), cut=!strcmp(argv[3],"cut"), alternating=!strcmp(argv[3],"exposure");
    picture = tex(target, OW, OH,''')
s=edit(s,'        through(n == 0 || alone);',r'''        if (adversarial) {
            // Front and back have strongly different color and motion.
            // Stair has just two rows of support per layer. Lock repeats
            // the identical vertical phase. Turn alternates motion across
            // the contour. Lamp is an emissive foreground above white.
            if (lockPhase) c[5]=0;
            float *d5=zb.contents;
            for (int y=0;y<H;++y) for (int x=0;x<W;++x) {
                const int i=y*W+x, r=y-3*H/4;
                const int layer=r<0 ? 0 : stair && r<2 ? 1:2;
                d5[i]=stair && r< -2 ? .005f : layer==0 ? .016f : layer==1 ? .011f:.007f;
                mv[i*2]=turn ? (x&1 ? 7:-7):0;
                mv[i*2+1]=layer==2 || (layer==1 && !r) ? -22:0;
                px[i*4]=layer==0 ? (lamp ? 4.f:.78f):.01f;
                px[i*4+1]=layer==1 ? .82f:.03f; px[i*4+2]=.01f;
            }
        }
        if (invalidate) for (int i=0;i<2*W*H;++i) mv[i]=65504;
        if (alternating) { v.f=(n&1) ? 1.25f:1.f; c[9]=v.u; }
        through(n == 0 || alone || cut);''')
s=edit(s,'        id<MTLCommandBuffer> b = [own_queue commandBuffer]; id<MTLBlitCommandEncoder> e = [b blitCommandEncoder];',r'''        if (!control || !plain || !up_scratch || !up_edge_taps || !up_edge_history[0]) {
            fprintf(stderr,"Upper bound was not active, no comparison\n"); return 2;
        }
        id<MTLCommandBuffer> b=[own_queue commandBuffer];
        id<MTLComputeCommandEncoder> rc=[b computeCommandEncoder];
        id<MTLComputePipelineState> same=upscale_pipeline(target,0);
        if (!same || !rc) return 2;
        struct { uint32_t w,h; float amount; uint32_t hdr; float sx,sy; } params={OW,OH,0,1,1,1};
        memcpy(&params.amount,c+10,4);
        [rc setComputePipelineState:same];
        [rc setBytes:&params length:sizeof params atIndex:0];
        [rc setTexture:up_scratch atIndex:0]; [rc setTexture:control atIndex:1];
        [rc dispatchThreadgroups:MTLSizeMake((OW+7)/8,(OH+7)/8,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
        [rc endEncoding];
        id<MTLBlitCommandEncoder> e=[b blitCommandEncoder];
        [e copyFromTexture:control sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0)
             sourceSize:MTLSizeMake(OW,OH,1) toBuffer:plain destinationOffset:(NSUInteger)(n-frames+SCORED)*OW*OH*8
             destinationBytesPerRow:OW*stride destinationBytesPerImage:OW*OH*stride];''')
s=edit(s,'destinationBytesPerRow:OW * 8 destinationBytesPerImage:OW * OH * 8];',
         'destinationBytesPerRow:OW * stride destinationBytesPerImage:OW * OH * stride];')
s=edit(s,'    assert(!restarted);',r'''    assert(!restarted);
    int16_t *refResidual=calloc(OW*OH,sizeof *refResidual);
    uint8_t *ref=malloc(OW*OH*4);
    long edited=0,worse=0,better=0; double errA=0,errB=0;
    long fragments=0;
    if (!ref || !refResidual) return 2;''')
s=edit(s,'double mae,spill,jump,mask;', 'double mae,spill,jump,mask,oldMae,oldSpill,oldJump;')
i=s.index('        for (int i = 0; i < OW * OH; i++) for (int k = 0; k < 4; k++) got')
j=s.index('        for (int y = 2; y < OH',i)
s=s[:i]+r'''        const uint8_t *normal=(const uint8_t *)plain.contents+(size_t)(n-frames+SCORED)*OW*OH*8;
        for (int i=0;i<OW*OH;++i) {
            const uint8_t *old=normal+i*stride,*now=(const uint8_t*)back+i*stride;
            int e=0,f=0;
            for (int pass=0;pass<2;++pass) {
                const uint8_t *raw=pass ? now:old;
                uint8_t *pic=pass ? got:ref;
                const uint32_t code=packed ? *(const uint32_t*)raw:0;
                for (int k=0;k<3;++k) {
                    const float v=packed ? ldexpf((code>>(9*k)) & 511u,(int)(code>>27)-24):((const __fp16*)raw)[k];
                    const int val=(int)(255*powf(fminf(fmaxf(v/light,0),1),1/2.2f)+.5f);
                    pic[4*i+k]=val;
                    if (pass) f+=abs(val-want[4*i+k]); else e+=abs(val-want[4*i+k]);
                }
                pic[4*i+3]=255;
            }
            if (memcmp(old,now,stride)) {
                ++edited; worse+=f-e>=30; better+=e-f>=30;
                errA+=e; errB+=f;
            }
        }
'''+s[j:]
s=edit(s,'                    r5->pixels++; r5->mae+=all/3.;',r'''                    const int er=ref[4*i]-want[4*i], eg=ref[4*i+1]-want[4*i+1], eb=ref[4*i+2]-want[4*i+2];
                    const int resid0=(band==2?-1:1)*polarity*(2*er-eg-eb);
                    r5->oldMae+=(abs(er)+abs(eg)+abs(eb))/3.;
                    r5->oldSpill+=fmax(0,resid0*.5);
                    if (valid5[aligned]==(uint8_t)(band+1)) r5->oldJump+=.5*abs(resid0-refResidual[aligned]);
                    const int older5=abs(er)+abs(eg)+abs(eb);
                    q5->pixels++; q5->mae+=all/3.; q5->oldMae+=older5/3.;
                    changed5[step]+=memcmp(ref+4*i,got+4*i,3)!=0;
                    worse5[step]+=all-older5>=30; better5[step]+=older5-all>=30;
                    if (valid5[aligned]==(uint8_t)(band+1)) {
                        q5->pairs++; q5->oldJump+=.5*abs(resid0-refResidual[aligned]);
                        q5->jump+=.5*abs(residual-prev5[aligned]);
                    }
                    refResidual[aligned]=resid0;
                    fragments+=memcmp(ref+4*i,got+4*i,3)!=0;
                    r5->pixels++; r5->mae+=all/3.;''')
if track=='arc':
    s=edit(s,'const int posX=x-(n-17)*tx, posY=y-(n-17)*ty;',r'''const int dxArc[]={-30,-20,0,20,30,20,0,-20};
            const int dyArc[]={0,2,4,2,0,-2,-4,-2};
            const int posX=x-dxArc[n%8],posY=y-dyArc[n%8];''')
i=s.index('        printf("%-16s n=%ld mask=')
j=s.index('    printf("T\\t%s\\n", trail_name(d));',i)
s=s[:i]+r'''        printf("%-16s n=%ld old/new MAE=%.3f/%.3f spill=%.3f/%.3f shimmer=%.3f/%.3f\n",
          bands[i],r.pixels,r.oldMae/r.pixels,r.mae/r.pixels,r.oldSpill/r.pixels,r.spill/r.pixels,
          r.oldJump/r.pairs,r.jump/r.pairs);
    }
    for(int i=0;i<2;++i) {
        struct stripe q=span5[i];
        if (!q.pixels) continue;
        printf("contour=%s n=%ld changed=%ld old/new MAE=%.3f/%.3f pairs=%ld shimmer=%.3f/%.3f worse10=%ld better10=%ld\n",
          i?"step":"flat",q.pixels,changed5[i],q.oldMae/q.pixels,q.mae/q.pixels,
          q.pairs,q.oldJump/fmax(q.pairs,1),q.jump/fmax(q.pairs,1),worse5[i],better5[i]);
    }
    const int controlCase=cut || invalidate || alternating || adversarial;
    const BOOL ok=controlCase ? edited==0 : errB<errA && better>10*worse && fragments>0;
    printf("edge_metal taps=%u packed=%d test=%s changed=%ld body=%ld MAE=%.3f/%.3f worse10=%ld better10=%ld result=%s\n",
        up_edge_taps,packed,argv[3],edited,fragments,errA/fmax(1,3*edited),errB/fmax(1,3*edited),worse,better,
        !controlCase && !fragments ? "NO_COVERAGE":ok?"PASS":"FAIL");
    if (!controlCase && !fragments) return 2;
    if (!ok) return 1;
'''+s[j:]
if mode in greys:
    # Signed luma spill toward the opposite material. Select polarity
    # from the independent, clean reference on the two sides of the lip.
    s=edit(s,'const int residual=(band==2?-1:1)*polarity*(2*dr-dg-db);',"""
                    const uint8_t *a5=want+(btm-3*OW)*4, *b5=want+(btm+4*OW)*4;
                    const int dir5=(band==2?-1:1)*(a5[0]+2*a5[1]+a5[2]>=b5[0]+2*b5[1]+b5[2]?1:-1);
                    const int residual=dir5*(dr+2*dg+db)/2;""")
    s=edit(s,'const int resid0=(band==2?-1:1)*polarity*(2*er-eg-eb);',
             'const int resid0=dir5*(er+2*eg+eb)/2;')
# Inverse project the ROI unrounded. For the temporal pair index only
# translate integer pixel centres, never round a rotated lattice (aliases).
low=.15 if mode=='stock' else .0875
old='const int posX=x-dxArc[n%8],posY=y-dyArc[n%8];' if track=='arc' else 'const int posX=x-(n-17)*tx, posY=y-(n-17)*ty;'
offs='dxArc[n%8], dy5=dyArc[n%8]' if track=='arc' else '(n-17)*tx, dy5=(n-17)*ty'
s=edit(s,old,f"""const float dx5={offs};
            const float rc5={cs:.12f}f, rs5={sn:.12f}f, sq5={math.sqrt(1+low*low):.12f}f;
            const int posX=(int)floorf(OW*.5f+rc5*(x+.5f-OW*.5f)-rs5*sq5*(y+.5f-OH*.5f)-dx5);
            const int alignedX=x-(int)roundf(rc5*dx5+rs5*sq5*dy5);
            const int posY=y-(int)roundf(rc5*dy5-rs5*dx5/sq5);""")
s=edit(s,'y<OH-22 && abs(posX','y<OH-22 && (unsigned)posY<OH && (unsigned)alignedX<OW && abs(posX')
# Timestamp the class to reject stale re-entry after leaving the ROI.
s=s.replace('valid5[aligned]==(uint8_t)(band+1)','valid5[aligned]==(uint8_t)(4*(n-1)+band+1)')
s=edit(s,'valid5[aligned]=(uint8_t)(band+1)','valid5[aligned]=(uint8_t)(4*n+band+1)')
if os.environ.get('EDGE_TRUTH','2') not in ('2','16'):
    raise ValueError('EDGE_TRUTH must be 2 or 16')
if os.environ.get('EDGE_TRUTH')=='16':
    # Only re-render pixels with different encoded results. This independent
    # 16x16 grid exposes the coverage quantization of the 2x2 truth fixture.
    s=edit(s,'// One sample a pixel, the picture moved',r'''int trail_subpixel(int d,int n,int seat,int x,int y,uint8_t *rgb) {
    const struct moment m=moment_of(d,n,seat);
    const struct eye e=eye_of(&m);
    double rgb5[3]={0}; int covered=0;
    for(int v=0;v<16;++v) for(int u=0;u<16;++u) {
        struct hit h; float c[3];
        linear(&m,&e,UX(x+(u+.5f)/16,OW),UX(y+(v+.5f)/16,OH),&h,c);
        covered+=h.id==OWN || h.id==CABIN;
        for (int j=0;j<3;++j) rgb5[j]+=powf(fminf(c[j],1),1/2.2f);
    }
    for(int j=0;j<3;++j) rgb[j]=(uint8_t)(255*rgb5[j]/256+.5);
    return covered;
}
// One sample a pixel, the picture moved''')
    s=edit(s,'int trail_frames(int d); const char *trail_name','''int trail_subpixel(int,int,int,int,int,uint8_t*);
int trail_frames(int d); const char *trail_name''')
    s=edit(s,'    long fragments=0;','''    long bad16=0,better16=0,rows16=0; double a16=0,b16=0;
    long fragments=0;''')
    s=edit(s,'                errA+=e; errB+=f;',r'''                errA+=e; errB+=f;
                if (edited>16384) { fprintf(stderr,"Refined truth exceeded 16384 changed pixels\n"); return 2; }
                uint8_t hi16[3];
                const int cov16=trail_subpixel(d,n,seat,i%OW,i/OW,hi16);
                int oe16=0,ne16=0;
                for (int j=0;j<3;++j) {
                    oe16+=abs(ref[4*i+j]-hi16[j]); ne16+=abs(got[4*i+j]-hi16[j]);
                }
                a16+=oe16; b16+=ne16; bad16+=ne16-oe16>=30; better16+=oe16-ne16>=30;
                if ((f-e>=30 || ne16-oe16>=30) && rows16++<30) {
                    printf("sample16 frame=%d xy=%d,%d own=%d/256 truth16=%d,%d,%d MAE2=%.1f/%.1f MAE16=%.1f/%.1f\n",
                           n,i%OW,i/OW,cov16,hi16[0],hi16[1],hi16[2],e/3.,f/3.,oe16/3.,ne16/3.);
                }''')
    s=edit(s,'    const int controlCase=cut',r'''    printf("truth16 changed=%ld MAE=%.3f/%.3f worse10=%ld better10=%ld\n",
        edited,a16/fmax(1,3*edited),b16/fmax(1,3*edited),bad16,better16);
    const int controlCase=cut''')
    # Keep the ordinary checks as well. The independent high-sample
    # measurement must corroborate improvements on the changed pixels.
    s=edit(s,'better>10*worse && fragments>0;',
             'better>10*worse && fragments>0 && b16<a16 && better16>10*bad16;')
(tmp/'compile.sh').write_text(s)
PY
. "$tmp/compile.sh"
[ "$mode" = cyan ] && export PAINT_CYAN=1
printf 'MetalFX edge test paint=%s path=%s jitter=%s sharp=.60\n' "$mode" "$path" "$phases"
for ticks in ${EDGE_TAPS:-4}; do
    case "$ticks" in 2|4) ;; *) exit 2 ;; esac
    for test in ${EDGE_CASES:-drive}; do
        case "$test" in drive|cut|exposure|motion|stairs|turn|lamp|lock) ;; *) exit 2 ;; esac
        env VICTORY_METALFX_WIRES=1 VICTORY_METALFX_DITHER=1 VICTORY_METAL_SHARPEN_LIMIT=1 VICTORY_METAL_CACHE="$tmp" \
            VICTORY_METAL_UPSCALER=metalfx VICTORY_METALFX_REACTIVE=1 TRAIL_SHARP=0.6 VICTORY_METALFX_EDGE_BOUNDS="$ticks" \
            "$tmp/t" 6 chase "$test"
    done
done
