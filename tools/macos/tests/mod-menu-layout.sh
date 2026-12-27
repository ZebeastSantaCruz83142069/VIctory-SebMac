#!/bin/sh
# The native menu's production Core Text painter on a CPU bitmap. No window,
# game, host input, screenshots, Metal device or user data are needed.
set -eu
cd "$(dirname "$0")/../../.."
src=tools/macos/metal-bridge.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
python3 -B - <<'PY'
from pathlib import Path
import re
rust = Path('crates/victory-hle/src/modules/gameinput_mods.rs').read_text()
bridge = Path('tools/macos/metal-bridge.sh').read_text()
gpu = Path('crates/victory-gpu/src/metal/bridge.rs').read_text()
def numbers(src, name, a, b):
    text = src.split(' '+name, 1)[1].split('=',1)[1].split(a,1)[1].split(b,1)[0]
    return [int(x.strip()) for x in text.split(',') if x.strip()]
pages = numbers(rust,'PAGES:', '[', ']')
counts = numbers(rust,'LENGTHS:', '[', ']')
offsets = numbers(rust,'SHIFTS:', '[', ']')
assert pages + [len(counts)] == numbers(bridge,'mod_start[]','{','}')
assert offsets == numbers(bridge,'mod_shift[]','{','}')
assert counts[2] == 4
counts[2] += 1   # Custom can be displayed, not selected as a preset.
assert counts == numbers(bridge,'mod_count[]','{','}')
assert re.search(r'const ABI: u64 = 54;', gpu)
assert re.search(r'^#define ABI 54$', bridge, re.M)
assert '(u64)row << 56' in Path("tools/macos/tests/mod-menu.sh").read_text()
print(f"F7 schema agrees across Rust and Metal, {len(pages)} pages, {len(counts)} rows")
PY
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreText/CoreText.h>
#include <assert.h>
#include <stdint.h>
#include <stdatomic.h>
#include <math.h>
typedef uint64_t u64;
static _Atomic u64 data[6], *mod_menu_word = data;
static CGRect textBounds[64];
static unsigned n, w, h, panels;
static CGFloat clockWidth, percentWidth;
static void checkType(NSString *s, CTLineRef line, double x, double baseline) {
    CGFloat a = 0, d = 0;
    double length = CTLineGetTypographicBounds(line,&a,&d,NULL);
    CGRect box = CGRectMake(x,baseline-a,length,a+d);
    if (!(x >= 0 && baseline >= a && x+length <= w && baseline+d <= h)) {
        fprintf(stderr,"text outside %ux%u at %.1f,%.1f: %s\n",w,h,x,baseline,s.UTF8String);
        abort();
    }
    for (unsigned i=0;i<n;i++) {
        if (CGRectIntersectsRect(CGRectInset(box,0,1.5), CGRectInset(textBounds[i],0,1.5))) {
            fprintf(stderr,"text overlaps on %ux%u at %.1f,%.1f: %s\n",w,h,x,baseline,s.UTF8String);
            abort();
        }
    }
    assert(n < 64);
    textBounds[n++] = box;
}
OBJC
sed -n '/^enum { MOD_W = /,/^\/\/ END_MOD_CANVAS/p; /^static BOOL mod_race_sample(/,/^}$/p' "$src" |
    sed '/if (right) x -= CTLineGetTypographicBounds/a\
    checkType(s,line,x,baseline);
'
cat <<'OBJC'
static void stableNumbers(void) {
    w=RACE_W; h=mod_race_h(1ull<<47);
    CGContextRef ctx=mod_canvas(w,h);
    assert(ctx);
    for (int k=0;k<10;k++) {
        n=0;
        NSString *sample = [NSString stringWithFormat:@"%d:%d%d.%d%d",k,k,k,k,k];
        mod_label(ctx,sample,294,36,29,YES,YES,0xffffff);
        mod_label(ctx,[NSString stringWithFormat:@"%d%d%%",k,k],294,60,13,YES,YES,0xffffff);
        assert(n==2);
        if (!k) { clockWidth=textBounds[0].size.width; percentWidth=textBounds[1].size.width; }
        assert(fabs(clockWidth-textBounds[0].size.width) < 0.01);
        assert(fabs(percentWidth-textBounds[1].size.width) < 0.01);
    }
    CGContextRelease(ctx);
}
static void paint(u64 state, BOOL effects, BOOL wide) {
    @autoreleasepool {
        w = wide ? MOD_WIDE_W : MOD_W;
        h = wide ? MOD_WIDE_H : MOD_H;
        n = 0;
        CGContextRef c = mod_canvas(w,h);
        assert(c);
        mod_paint(c,state,effects,wide);
        assert(n >= 24);
        uint8_t *p = CGBitmapContextGetData(c);
        assert(p[3] == 0 && p[((h*MOD_SCALE/2)*w*MOD_SCALE+w*MOD_SCALE/2)*4+3] == 255);
        CGContextRelease(c);
        panels++;
    }
}
static void inside(struct mod_layout b,double width,double height) {
    assert(b.w >= 1 && b.h >= 1 && b.x >= 0 && b.y >= 0 && b.x + b.w <= width && b.y + b.h <= height);
}
int main(void) {
    @autoreleasepool {
        for(int wide=0;wide<=1;wide++) {
            for (u64 row=0;row<MOD_ROWS;row++) {
                u64 state=(1ull<<63)|(row<<56);
                for(u64 v=0;v<MAX(1,mod_count[row]);v++) {
                    u64 word = state|(v<<mod_shift[row]);
                    assert(mod_value(word,row)==v);
                    paint(word,YES,wide);
                }
                paint(state,NO,wide);
            }
            for(u64 code=1;code<=3;code++) paint((1ull<<63)|(code<<61),YES,wide);
            paint((1ull<<63)|(12ull<<56)|(1ull<<23),YES,wide);
            paint((1ull<<63)|(12ull<<56)|(1ull<<22),NO,wide);
            paint(~0ull,YES,wide);
        }
        stableNumbers();
        struct mod_race sample = {0};
        mod_menu_word = NULL;
        assert(!mod_race_sample(&sample));
        mod_menu_word = data;
        data[2] = 1;
        assert(!mod_race_sample(&sample));
        data[3] = 7; data[4] = 18; data[5] = 224; data[2] = 2;
        assert(mod_race_sample(&sample));
        assert(sample.clock==7 && sample.stats==18 && sample.inputs==224);
        unsigned cards = 0;
        for(u64 kind=1;kind<=3;kind++) for (u64 mode=0;mode<=2;mode++) for(int v=0;v<4;v++) {
            @autoreleasepool {
                const u64 state = kind<<47;
                w = RACE_W; h = mod_race_h(state);
                n = 0;
                struct mod_race r = {
                    (mode<<60) | (v ? ((1ull<<60)-1) : 0),
                    v==0 ? 0 : 4095 | (v==1 ? 0 : (1ull<<45)|(400ull<<12)|((u64)(v==2 ? 0 : 0x1fffff)<<24)),
                    v==0 ? 0 : 100|(100<<8)|(200<<16)|((v==1 ? 2 : 3)<<24)
                };
                CGContextRef c = mod_canvas(w,h);
                assert(c);
                mod_paint_race(c,state,r);
                assert(n >= 2);
                CGContextRelease(c);
                ++cards;
            }
        }
        const double windows[][2] = {{320,180},{640,360},{1152,648},{1024,768},{1280,720},{1920,1080},
            {2560,1440},{2560,1600},{3440,1440},{4112,2580},{5120,2880}};
        unsigned fits = 0;
        for(unsigned i=0;i<sizeof windows/sizeof windows[0];i++) {
            for(int d=1;d<=3;d++) {
                const double width = windows[i][0], height = windows[i][1];
                struct mod_layout panel = mod_fit(width,height,d);
                inside(panel,width,height);
                for(u64 kind=1;kind<=3;kind++) for (u64 pos=0;pos<=2;pos++) {
                    struct mod_layout b = mod_race_fit(width,height,d,(kind<<47)|(pos<<49));
                    inside(b,width,height);
                    ++fits;
                }
            }
        }
        printf("F7 CPU layout passed for %u panels, %u dashboards and %u fits\n",panels,cards,fits);
    }
}
OBJC
} > "$tmp/menu.m"
/usr/bin/clang -mmacosx-version-min=15.0 -O1 -fobjc-arc -Wall -Wno-unused-function \
    -framework Foundation -framework CoreGraphics -framework CoreText "$tmp/menu.m" -o "$tmp/menu"
ulimit -c 0
"$tmp/menu"
