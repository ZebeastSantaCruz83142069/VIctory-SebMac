#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Evaluate fast camera motion against independently changing edge polarities.
# Each source is physically shifted by 96,46 pixels in opposite directions.
# The midpoint marks stay fixed while subpixel phases and normal angles vary.
# Accepts an optional path to the bridge script.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src=${1:-"$here/../metal-bridge.sh"}
base=$here
trial=$src
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
/usr/bin/python3 -IB - "$base/fg-clarity.sh" "$d/tint-test.sh" <<'PY'
from pathlib import Path
import sys
s=Path(sys.argv[1]).read_text()
def change(a,b):
 global s
 assert s.count(a)==1
 s=s.replace(a,b)
change('device float2 *out', 'device uint2 *out')
change('H=192*16','H=192*16+32')
change(' float g=m==10?1.2f:1.0f,w=m==11?0.0f:0.5f;',r''' float g=m==14?1.2f:1.0f,w=m==15?0.0f:(m==6||m==7?.501f:.5f); if(m==12)k.flags|=1024u; if(m==13)k.flags|=2u;\n"
" if(m==16u){ uint pose=p.x/256u; w=(pose&1u)!=0u ? .501f : .5f;\n"
"   float2 axis=(pose&2u)!=0u?float2(0,1):float2(1,0);\n"
"   s=float2(96,46)+axis*(w>.5f?-.5f:.5f); x=q+s; y=q-s; }''')
change(' out[p.y*k.osz.x+p.x]=float2(prior(k,a,b,x,y,l,r,g,1.0f,w).r,crisp(k,a,b,x,y,l,r,g,1.0f,w).r); }',r''' float3 u=prior(k,a,b,x,y,l,r,g,1.0f,w),v=crisp(k,a,b,x,y,l,r,g,1.0f,w);\n"
" const uint3 c=uint3(round(clamp(u,0.f,255.f))),d=uint3(round(clamp(v,0.f,255.f)));\n"
" out[p.y*(k.osz.x-224u)+p.x]=uint2(c.x+(c.y<<8u)+(c.z<<16u),d.x+(d.y<<8u)+(d.z<<16u)); }''')
change('float2 q=float2(p)+0.5f,s=offset[(p.x/32u)%8u],x=q+s,y=q-s;', 'float2 q=float2(p)+0.5f+float2(112.f,64.f),s=offset[(p.x/32u)%8u]+float2(96.f,46.f),x=q+s,y=q-s;')
change('static unsigned A[W*H],B[W*H],C[W*H];', '''static unsigned A[W*H],B[W*H],C[W*H];
static id<MTLTexture> offsetImage(id<MTLDevice> d,const unsigned *plane,int direction){
 MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W+224 height:H+128 mipmapped:NO];
 desc.storageMode=MTLStorageModeShared;desc.usage=MTLTextureUsageShaderRead;
 id<MTLTexture> t=[d newTextureWithDescriptor:desc];assert(t);
 [t replaceRegion:MTLRegionMake2D(112+96*direction,64+46*direction,W,H) mipmapLevel:0 withBytes:plane bytesPerRow:4*W];
 return t;
}''')
change('texture(d,W,H,MTLPixelFormatRGBA8Unorm,A,4)', 'offsetImage(d,A,1)')
change('texture(d,W,H,MTLPixelFormatRGBA8Unorm,B,4)', 'offsetImage(d,B,-1)')
change('static const float delta[8][2]={{0,0},{.125f,-.25f},{.5f,0},{1.375f,.75f},{2,-1.5f},{3.5f,2.5f},{-5.25f,1.75f},{-7.55f,3.9f}};', 'static const float delta[8][2]={{0,0},{-.187f,.344f},{.471f,-.301f},{1.781f,.56f},{2.493f,-1.426f},{3.197f,2.647f},{-5.35f,1.51f},{-7.46f,3.7f}};')
a=s.index('int main(void){@autoreleasepool {')
b=s.index(' id<MTLDevice>d=',a)
s=s[:a]+r'''
// The last strip repeats the same shifted edge at half-pixel phase.
// Pose bits choose the dominant frame, axis and red or blue channel.
static unsigned crossing(int x,int y,int frameA){
 const int pose=x/256,tile=x/32%8,own=(pose&1)==frameA;
 const int u=((pose&2)?y:x)%32-(own?16:17),v=((pose&2)?x:y)%32-16;
 const int g=u<0?10:u==0?140:254;
 int c=g;
 // A one-code variation can reverse the far color difference.
 if(tile>=1&&tile<=3&&!own)c=180+(u>=1?tile-2:0);
 // Or it can change the sign of a nearly perpendicular local edge.
 if(tile>=4&&tile<=6){
   if(own)c=v<0?0:v>0?190:128+(u==1?tile-5:0);
   else c=u<=-2?0:u>=1?255:128;
 }
 return 0xff000000u|((pose&4)?128:c)|(g<<8)|(((pose&4)?c:128)<<16);
}
static int correction(const unsigned pair[2],int shift){
 return (int)((pair[1]>>shift)&255)-(int)((pair[0]>>shift)&255);
}
static unsigned rgb(int m,double x,double y,double c,double s,double phase,int which){
 int gray=(int)(shade(m==1?1:m==2?3:0,x,y,c,s,phase)&255);
 int r=gray,g=gray,b=gray;
 if(m==0){r=244-gray;b=25+gray*.8;}
 if(m==1){r=8+.93*gray;b=237-.86*gray;}
 if(m==2){r=230-.78*gray;b=10+.77*gray;}
 if(m==3){r=gray;b=255-gray;}
 // A moving highlight can cross a green edge. Make the other
 // channel reverse direction between endpoints, so at the desired
 // midpoint it is uniform. The two endpoint ranges still coincide.
 if(m>=4&&m<=11){
   const int z=m>=8?shade(m==8||m==9?1:0,x,y,c,s,phase-.117)&255:gray;
   int *q=(m&1)?&b:&r;
   *q=which==2?128:((which==0)^(m==6||m==7||m>=10))?255-z:z;
 }
 // Preserve one-sided, reset, HDR and exposure controls.
 return 0xff000000u|(unsigned)r|((unsigned)g<<8)|((unsigned)b<<16);
}
int main(void){@autoreleasepool {
 for(int j=0;j<H;j++)for(int i=0;i<W;i++){
  int k=j*W+i,h=(i/32)%8,m=j/192;
  if(m==16){A[k]=crossing(i,j,1);B[k]=crossing(i,j,0);continue;}
  double x=i%32-15.5,y=j%32-15.5,dx=delta[h][0],dy=delta[h][1];
  double angle=(i/256+.315)*M_PI/8,c=cos(angle),s=sin(angle),f=((j/32)%6-2.5)/6;
  A[k]=rgb(m,x-dx,y-dy,c,s,f,0);B[k]=rgb(m,x+dx,y+dy,c,s,f,1);C[k]=rgb(m,x,y,c,s,f,2);
 }
'''+s[b:]
a=s.index(' float(*p)[2]=buf.contents;')
b=s.index(' return fail?1:0;',a)
s=s[:a]+r''' unsigned(*p)[2]=buf.contents;
 int fail=0;
 for(int m=0;m<16;m++){
  int n=0,guarded=0,peak=0,unsup=0,changed=0,excess=0,left=0,right=0;
  int before=0,after=0,worse=0,better=0,flop0=0,flop1=0;
  for(int j=m*192;j<(m+1)*192;j++)for(int i=0;i<W;i++){
   if(i%32<10||i%32>=22||j%32<10||j%32>=22)continue;
   int k=j*W+i,h=i/32%8;
   for(int ch=0;ch<3;ch++){
     int a=(p[k][0]>>(8*ch))&255,b=(p[k][1]>>(8*ch))&255;
     const int delta=abs(a-b),t=(C[k]>>(8*ch))&255;
     if(!h&&delta)fail++;
     if(m>=4&&m<=11&&ch==((m&1)?2:0)){
       guarded++;unsup+=delta>0;peak=MAX(peak,delta);
       int e0=abs(a-t),e1=abs(b-t);before+=e0;after+=e1;
       worse+=e1>e0;better+=e1<e0;
     } else {
       changed+=a!=b;left+=abs(t-a);right+=abs(t-b);excess+=abs(t-a)<=1&&abs(t-b)>2;
       // Adjacent displacement tiles share the same midpoint. Measure
       // phase variation on channels where reconstruction is allowed.
       if(h) {
         assert(((C[k-32]>>(8*ch))&255)==t);
         flop0+=abs(a-(int)((p[k-32][0]>>(8*ch))&255));
         flop1+=abs(b-(int)((p[k-32][1]>>(8*ch))&255));
       }
     }
     n++;
   }
  }
  printf("rgb %02d n=%d supportedChanges=%d supportedError=%d/%d severe=%d unsupported=%d of %d peak=%d phase=%d/%d\n",
     m,n,changed,left,right,excess,unsup,guarded,peak,flop0,flop1);
  if(guarded)printf("reversal %02d error=%d/%d improved=%d worse=%d\n",m,before,after,better,worse);
  fail+=unsup!=0||excess!=0||flop1>flop0;
  if(m>=12)fail+=changed!=0;
  if(m<12)fail+=!changed||right>left;
  if(m<4)fail+=right*100>=left*98;
 }
 int flat=0,cross=0;
 assert(W>=2048&&W%256==0);
 for(int i=16;i<W;i+=256){
  const unsigned (*samples)[2]=p+(H-16)*W+i;
  const int lift=correction(samples[0],8),shift=((i/256)&4)?16:0;
  fail+=lift>-3; // A matched edge must still get real recovery.
  for(int t=1;t<=3;t++){
   flat=MAX(flat,abs(correction(samples[32*t],8)-lift));
   cross=MAX(cross,abs(correction(samples[32*(t+3)],shift)));
  }
 }
 printf("edge polarity flat=%d perpendicular=%d\n",flat,cross);
 fail+=flat>1||cross>1;
 printf("tint findings=%d\n",fail);
'''+s[b:]
Path(sys.argv[2]).write_text(s)
PY
sh "$d/tint-test.sh" "$trial" "$base/fg-motion.sh"
