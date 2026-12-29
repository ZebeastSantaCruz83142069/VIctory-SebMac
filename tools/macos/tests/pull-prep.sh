#!/bin/bash
# Check the indirect clamp count against an independent post-pass scan.
# Use plain C for the two immutable Metal buffer properties.
set -euo pipefail
cd "$(dirname "$0")/../../.."
bin=$(mktemp -t victory-pull-count)
trap 'unlink "$bin"' EXIT
python3 -B - <<'PY' | xcrun clang -O2 -Wall -x c - -o "$bin"
from pathlib import Path
b=Path('tools/macos/metal-bridge.sh').read_text()
print(r'''
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <stdatomic.h>
typedef uint64_t u64;
enum { K_PASS=1,K_END_PASS,K_PARGS,K_INDIRECT,K_DRAW_MESH,N=768 };
struct Resource { u64 length,gpuAddress; };
struct Result {
    u64 n_jobs;
    int32_t ind[N],dir[N];
    unsigned char bytes[N*32];
};
static u64 w[40*N],args[N][4];
static int32_t merge[N];
static unsigned rollbacks;
''')
for line in b.splitlines():
    if line.startswith(('struct pull_draw {','struct pull_job {')):print(line)
print(b[b.index('static inline int needs_draw_clamp('):b.index('// Called with submit_lock held. On a split')])
print("static void check(unsigned mode, u64 words) {")
print('''
    struct Result output, *r=&output;
    memset(r,0,sizeof *r);
    struct Resource mem={mode&1 ? 12000 : mode&2 ? 4096 : 1048576,0x123456789ull};
    struct Resource ring={1048576,0xabcdef876ull};
    struct Resource *scratch=&mem,*pull_ring_buf=&ring;
    struct pull_draw list[N]={0}, *pull_draws=(mode&4) ? NULL : list;
    int32_t *pull_ind=mode&8 ? NULL : r->ind, *pull_dir=mode&16 ? NULL : r->dir;
    int32_t *merge_role=mode&32 ? merge : NULL, *dm_role=NULL;
    u64 at=0,len=1,indirect_seen=3,dmesh_seen=5,indirect=N,dmesh=N;
    int batch_here=(mode&64)!=0;
    u64 prep_to=mode&128 ? 1 : words;
    u64 pull_n=0,scratch_used=16,tlab_used=0,tlab_cap=mode&256 ? 448 : N*32,pargs=N;
    uint8_t *tlab_ptr=r->bytes;
    u64 *clamped_at=mode&512 ? NULL : &r->n_jobs;
    _Atomic u64 pull_unplaced=0;
    u64 empty_pulls=0;
''')
s=b
raw=s[s.index('        const u64 pull_rec_limit ='):s.index('        static u64 tlab_serial[32];')]
i=s.index('                const u64 pull_first = pull_n;')
j=s.index('                    if (pulled) {',i)
raw+=s[i:j]+'\n                }\n'
i=s.index('                if (clamped_at && scratch) {',j)
j=s.index('                    if (n_jobs > 0) {',i)
raw+=s[i:j]+'\n r->n_jobs=n_jobs; }\n'
print(raw.replace('scratch.', 'scratch->').replace('pull_ring_buf.', 'pull_ring_buf->').replace('__unsafe_unretained id<MTLBuffer> ib = OBJ(c[1]);','struct Resource ib={0,c[1]};'))
print(r'''
    u64 expected=0, index=indirect_seen;
    for(u64 pos=at+len; pos<prep_to; ) {
        unsigned op=w[pos]&65535, size=(w[pos]>>16)&65535;
        if (!size || (!batch_here && (op==K_PASS || op==K_END_PASS))) break;
        if (op==K_INDIRECT && size==17) {
            if (clamped_at && w[pos+1]!=2 && w[pos+2] && w[pos+5] &&
                !(merge_role && merge_role[index]) && !(pull_ind && pull_ind[index])) ++expected;
            ++index;
        }
        pos+=size;
    }
    assert(r->n_jobs==expected);
    if (counted_clamps && clamped_at) assert(prepared_clamps==expected);
    if (atomic_load(&pull_unplaced)) {
        assert(!counted_clamps && !pull_n);
        ++rollbacks;
    }
    assert(empty_pulls<=dmesh);
}
int main(void) {
    u64 n=1;
    for(unsigned i=0;i<640;i++) {
        if(i==320){w[n++]=65536|K_END_PASS;w[n++]=65536|K_PASS;}
        if(i%13) {
            w[n]=(16<<16)|K_PARGS;
            u64 *p=w+n+1;
            args[i][2]=i+1;p[0]=(uintptr_t)args[i];p[1]=32;p[4]=0;p[5]=8;p[6]=1;p[7]=96;p[8]=32;p[14]=i%7==0;
            n+=16;
        }
        u64 *c=w+n+1;
        if(i%4) {
            w[n]=(17<<16)|K_INDIRECT;
            c[0]=i%17 ? 3 : 2;c[1]=i%31 ? 0x123000ull : 0;c[2]=i*16;c[4]=i%19 ? 1 : 0;c[5]=i%23 ? 0 : 1;
            n+=17;
        } else {
            w[n]=(7<<16)|K_DRAW_MESH;c[0]=i%17;c[1]=c[2]=1;n+=7;
        }
    }
    for(unsigned i=0;i<N;i++) merge[i]=i%13==0 ? 1 : i%17==0 ? -1 : 0;
    for(unsigned mode=0;mode<1024;mode++) check(mode,n);
    assert(rollbacks);
    printf("1024 matching clamp counts including %u allocation rollbacks\n",rollbacks);
}
''')
PY
"$bin"
