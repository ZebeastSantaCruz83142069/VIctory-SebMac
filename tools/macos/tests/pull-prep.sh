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
static unsigned rollbacks, address_reads, saved_reads, changes;
static u64 address(u64 handle) { return (handle << 20) + 0x8910000000ull; }
''')
for line in b.splitlines():
    if line.startswith(('struct pull_draw {','struct pull_job {')):print(line)
helpers=b[b.index('static inline int needs_draw_clamp('):b.index('// Called with submit_lock held. On a split')]
print(helpers.replace('__unsafe_unretained id<MTLBuffer> ib = OBJ(c[1]);',
                      'struct Resource ib={0,address(c[1])}; address_reads++;'))
print("static void check(unsigned mode, u64 words) {")
print('''
    address_reads=0;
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
print(raw.replace('scratch.', 'scratch->').replace('pull_ring_buf.', 'pull_ring_buf->'))
print(r'''
    u64 expected=0, index=indirect_seen, direct=dmesh_seen;
    u64 order=0, handle=0, kept=0, reads=0;
    const u64 *pa=NULL;
    for(u64 pos=at+len; pos<prep_to; ) {
        unsigned op=w[pos]&65535, size=(w[pos]>>16)&65535;
        if (!size || (!batch_here && (op==K_PASS || op==K_END_PASS))) break;
        const u64 *c=w+pos+1;
        int32_t role=0;
        if (op==K_PASS || op==K_END_PASS) pa=NULL;
        if (op==K_PARGS && size==16) pa=c;
        if (op==K_INDIRECT && size==17) {
            if (clamped_at && w[pos+1]!=2 && w[pos+2] && w[pos+5] &&
                !(merge_role && merge_role[index]) && !(pull_ind && pull_ind[index])) ++expected;
            if (pull_ind) role=pull_ind[index];
            ++index;
        }
        if (op==K_DRAW_MESH && size==7) {
            if (pull_dir) role=pull_dir[direct];
            if (role<0) assert(c[0]==0);
            ++direct;
        }
        if (role>0) {
            // A draw's dispatch record, arguments and final ring slot
            // are assigned in command order even across direct draws.
            assert(pa && (u64)role==order+1 && order<pull_n);
            const struct pull_draw *pd=&list[order];
            assert(pd->pa==pa && pd->out_off==16+order*64 && pd->toff==order*32);
            u64 patched[4];
            memcpy(patched, r->bytes+pd->toff, sizeof patched);
            assert(patched[0]==mem.gpuAddress+pd->out_off && patched[1]==ring.gpuAddress);
            assert(patched[2]==((const u64 *)(uintptr_t)pa[0])[2]);
            if (op==K_INDIRECT) {
                assert(pd->args_gpu==address(c[1])+c[2] && !pd->groups);
                if (handle!=c[1]) { changes+=(handle!=0); handle=c[1]; ++reads; }
                ++kept;
            } else assert(!pd->args_gpu && pd->groups==c[0]);
            ++order;
        }
        if (op==K_INDIRECT || op==K_DRAW_MESH) pa=NULL;
        pos+=size;
    }
    assert(order==pull_n);
    if (!atomic_load(&pull_unplaced)) {
        assert(address_reads==reads);
        saved_reads+=(unsigned)(kept-reads);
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
            c[0]=i%17 ? 3 : 2;c[1]=i%31 ? 0x123000ull+((i/9)%3) : 0;c[2]=i*16;c[4]=i%19 ? 1 : 0;c[5]=i%23 ? 0 : 1;
            n+=17;
        } else {
            w[n]=(7<<16)|K_DRAW_MESH;c[0]=i%17;c[1]=c[2]=1;n+=7;
        }
    }
    for(unsigned i=0;i<N;i++) merge[i]=i%13==0 ? 1 : i%17==0 ? -1 : 0;
    for(unsigned mode=0;mode<1024;mode++) check(mode,n);
    assert(rollbacks && saved_reads && changes);
    printf("pull order unchanged, %u address changes, %u duplicate lookups avoided\n",changes,saved_reads);
    printf("1024 matching clamp counts including %u allocation rollbacks\n",rollbacks);
}
''')
PY
"$bin"
