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
assert re.search(r'const ABI: u64 = 65;', gpu)
assert re.search(r'^#define ABI 65$', bridge, re.M)
# The Rust indices must match the append-only Wine call table. A working
# F7 layout does not, by itself, verify the new renderer entries.
calls = bridge.split('const void *__wine_unix_call_funcs[] = {',1)[1].split('};',1)[0]
calls = [s.strip() for s in calls.split(',') if s.strip()]
assert len(calls) == 30 and calls[27:] == ['memory_writable', 'layer_ready', 'small_pass_ready']
for name,number in [('RainReady',28),('SmallPassReady',29)]:
    assert re.search(r'\b' + name + r'\s*=\s*' + str(number) + r'\b',gpu)
stream = Path('crates/victory-gpu/src/metal/stream.rs').read_text()
for rust, metal, number in [('WireResolve','K_WIRE_RESOLVE',30),('SmallPass','K_SMALL_PASS',31)]:
    assert re.search(r'\b' + rust + r'\s*=\s*' + str(number) + r'\b',stream)
    assert re.search(r'\b' + metal + r'\s*=\s*' + str(number) + r'\b',bridge)
assert '(u64)row << 56' in Path("tools/macos/tests/mod-menu.sh").read_text()
print(f"F7 schema agrees across Rust and Metal, {len(pages)} pages, {len(counts)} rows")
PY
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreText/CoreText.h>
#include <assert.h>
#include <os/lock.h>
#include <stdint.h>
#include <stdatomic.h>
#include <math.h>
#include <time.h>
typedef uint64_t u64;
static _Atomic u64 data[7], *mod_menu_word = data;
// Every line of the picture being painted: what it says and the room it takes.
static CGRect bounds[64];
static NSString *said[64];
static unsigned n, w, h, panels;
static unsigned prompts[3]; // Return, A, Cross, including the footer
static double margin;
static void checkType(NSString *s, CTLineRef line, double x, double baseline) {
    CGFloat a = 0, d = 0;
    double length = CTLineGetTypographicBounds(line,&a,&d,NULL);
    CGRect box = CGRectMake(x,baseline-a,length,a+d);
    if (!(x >= margin-0.5 && baseline >= a && x+length <= w-margin+0.5 && baseline+d <= h)) {
        fprintf(stderr,"text outside %ux%u at %.1f,%.1f, %.1f wide: %s\n",w,h,x,baseline,length,s.UTF8String);
        abort();
    }
    for (unsigned i=0;i<n;i++) {
        if (CGRectIntersectsRect(CGRectInset(box,0,1.5), CGRectInset(bounds[i],0,1.5))) {
            fprintf(stderr,"text overlaps on %ux%u at %.1f,%.1f: %s and %s\n",w,h,x,baseline,s.UTF8String,said[i].UTF8String);
            abort();
        }
    }
    assert(n < 64);
    said[n] = s;
    bounds[n++] = box;
}
OBJC
sed -n '/^enum { MOD_W = /,/^\/\/ END_MOD_CANVAS/p; /^static BOOL mod_race_sample(/,/^}$/p' "$src" |
    sed '/^        x -= align < 0 /a\
    checkType(s,line,x,baseline);
/^static void mod_return(/ {
n
a\
    ++prompts[0];
}
/^static void mod_key(/ {
n
a\
    if (key == MOD_KEY_A) ++prompts[playstation ? 2 : 1];
}
'
cat <<'OBJC'
static const CGRect *find(NSString *s) {
    for (unsigned i=0;i<n;i++) if ([said[i] isEqualToString:s]) return &bounds[i];
    return NULL;
}
static void must(BOOL there, NSString *s, NSString *where) {
    if ((find(s) != NULL) == there) return;
    fprintf(stderr,"%s: %s \"%s\". It says:",where.UTF8String,there ? "no" : "an unwanted",s.UTF8String);
    for (unsigned i=0;i<n;i++) fprintf(stderr," [%s]",said[i].UTF8String);
    fprintf(stderr,"\n");
    abort();
}
static double endOf(NSString *s) { const CGRect *b = find(s); assert(b); return CGRectGetMaxX(*b); }

static const u64 OPEN = 1ull<<63;
// Nothing timed yet, a usual session, and the longest times the clock can show.
static const struct mod_race none = {0}, usual = { (2ull<<60)|4502|(8230ull<<20)|(8014ull<<40), 3|(1ull<<45)|((u64)(216+(1<<20))<<24), 0 },
    longest = { (2ull<<60)|((1ull<<60)-1), 4095|(1ull<<45)|(0x1fffffull<<24), 0 };
static void paint(u64 state, u64 extra, struct mod_race race, BOOL effects, BOOL wide) {
    @autoreleasepool {
        w = wide ? MOD_WIDE_W : MOD_W;
        h = wide ? MOD_WIDE_H : MOD_H;
        n = 0;
        prompts[0] = prompts[1] = prompts[2] = 0;
        margin = wide ? 16 : 18;
        CGContextRef c = mod_canvas(w,h);
        assert(c);
        mod_paint(c,state,extra,race,effects,wide);
        assert(n >= 24);
        uint8_t *p = CGBitmapContextGetData(c);
        assert(p[3] == 0 && p[((h*MOD_SCALE/2)*w*MOD_SCALE+w*MOD_SCALE/2)*4+3] == 255);
        CGContextRelease(c);
        // The one hint keeps its size: it is written to fit, not shrunk to fit.
        static double hintHeight[2];
        const double line = (wide ? 257 : 345)+(wide ? 22 : 24);
        BOOL hinted = NO;
        for (unsigned i=0;i<n;i++) if (fabs(CGRectGetMinX(bounds[i])-(margin+1)) < 0.01 && CGRectGetMinY(bounds[i]) < line && CGRectGetMaxY(bounds[i]) > line) {
            if (!hintHeight[wide]) hintHeight[wide] = bounds[i].size.height;
            if (fabs(hintHeight[wide]-bounds[i].size.height) > 0.01) { fprintf(stderr,"hint too long: %s\n",said[i].UTF8String); abort(); }
            hinted = YES;
        }
        assert(hinted);
        panels++;
    }
}
static void inside(struct mod_layout b,double width,double height) {
    assert(b.w >= 1 && b.h >= 1 && b.x >= 0 && b.y >= 0 && b.x + b.w <= width && b.y + b.h <= height);
}
// Digits hold their places, whatever they are.
static void stableNumbers(void) {
    w=RACE_W; h=mod_race_h(1ull<<47); margin=0;
    CGContextRef ctx=mod_canvas(w,h);
    assert(ctx);
    double clock=0, percent=0;
    for (int k=0;k<10;k++) {
        n=0;
        mod_text(ctx,[NSString stringWithFormat:@"%d:%d%d.%d%d",k,k,k,k,k],294,36,29,YES,1,0xffffff);
        mod_text(ctx,[NSString stringWithFormat:@"%d%d%%",k,k],294,60,13,YES,1,0xffffff);
        assert(n==2);
        if (!k) { clock=bounds[0].size.width; percent=bounds[1].size.width; }
        assert(fabs(clock-bounds[0].size.width) < 0.01 && fabs(percent-bounds[1].size.width) < 0.01);
    }
    CGContextRelease(ctx);
}
static unsigned cards;
static void card(u64 kind, struct mod_race r) {
    w = RACE_W; h = mod_race_h(kind<<47); n = 0; margin = 13;
    CGContextRef c = mod_canvas(w,h);
    assert(c);
    mod_paint_race(c,kind<<47,r);
    CGContextRelease(c);
    ++cards;
}
static struct mod_race times(u64 mode, u64 now, u64 last, u64 best, u64 done, int gap, BOOL known, u64 left) {
    return (struct mod_race){ (mode<<60)|now|(last<<20)|(best<<40), done|(left<<12)|((u64)known<<45)|((u64)(gap+(1<<20))<<24), 0 };
}
static void readout(void) {
    const u64 MAX_ = (1<<20)-1;
    const struct { NSString *name; struct mod_race r; NSString *text[6]; } laps[] = {
        {@"not started", times(0,0,0,0,0,0,NO,0), {@"LAP TIMER",@"7 starts it",@"0:00.00",@"BEST"}},
        {@"first lap", times(1,4502,0,0,0,0,NO,0), {@"LAP 1",@"7 marks a lap",@"0:45.02",@"BEST"}},
        {@"slower", times(1,206,8230,8014,3,216,YES,0), {@"LAP 4",@"0:02.06",@"1:22.30",@"1:20.14",@"+2.16",@"BEST"}},
        {@"faster", times(1,206,7925,7925,4,-89,YES,399), {@"LAP 5",@"0:02.06",@"−0.89",@"NEW BEST"}},
        {@"faster, some time ago", times(1,900,7925,7925,4,-89,YES,0), {@"LAP 5",@"0:09.00",@"−0.89",@"BEST"}},
        {@"a tie", times(1,206,7925,7925,5,0,YES,399), {@"LAP 6",@"0:02.06",@"0.00",@"BEST"}},
        {@"paused", times(2,65999,61234,61102,11,132,YES,0), {@"PAUSED",@"8 resumes",@"10:59.99",@"10:12.34",@"10:11.02",@"+1.32"}},
        {@"longest", times(2,MAX_,MAX_-1,MAX_-2,4095,(1<<20)-1,YES,0), {@"PAUSED",@"174:45.75",@"174:45.74",@"174:45.73",@"+10485.75",@"BEST"}},
        {@"longest, faster", times(1,MAX_,MAX_-1,MAX_-2,4095,-(1<<20),YES,400), {@"LAP 4096",@"174:45.75",@"174:45.74",@"174:45.73",@"−10485.76",@"NEW BEST"}},
    };
    const u64 rest = 100ull<<16, on = 3ull<<24;
    const struct { u64 inputs; NSString *text[3]; } pads[] = {
        {on|rest, {@"BRAKE",@"STEER",@"GAS"}}, {on|rest|100|(100<<8), {@"GAS",@"100%",@"0%"}},
        {on|(64ull<<16)|72, {@"L 36%",@"72%",@"0%"}}, {on|(145ull<<16)|(65<<8), {@"R 45%",@"65%",@"0%"}},
        {on|100|(100<<8), {@"L 100%",@"100%",@"STEER"}}, {on|(200ull<<16)|100|(100<<8), {@"R 100%",@"100%",@"STEER"}},
        {on|(99ull<<16), {@"L 1%",@"0%",@"STEER"}}, {on|~(~0ull<<24), {@"R 100%",@"100%",@"STEER"}},
        {(1ull<<25)|rest, {@"DRIVING INPUTS",@"V switches to driving controls",@"DRIVING INPUTS"}},
        {0, {@"DRIVING INPUTS",@"Waiting for the controls",@"DRIVING INPUTS"}},
    };
    for (unsigned i=0;i<sizeof laps/sizeof laps[0];i++) for (unsigned p=0;p<sizeof pads/sizeof pads[0];p++) for (u64 kind=1;kind<=3;kind++) @autoreleasepool {
        struct mod_race r = laps[i].r;
        r.inputs = pads[p].inputs;
        card(kind,r);
        for (int k=0;k<6;k++) if (laps[i].text[k]) must(kind != 3,laps[i].text[k],laps[i].name);
        for (int k=0;k<3;k++) must(kind != 2,pads[p].text[k],laps[i].name);
        if (kind == 3) continue;
        // Whatever the times, every column ends where it always does.
        const double edges[] = {97,195,295};
        NSString *const heads[] = {@"LAST",find(@"NEW BEST") ? @"NEW BEST" : @"BEST",@"Δ PRIOR BEST"};
        for (int k=0;k<3;k++) {
            assert(fabs(endOf(heads[k])-edges[k]) < 0.01);
            unsigned under = 0;
            for (unsigned j=0;j<n;j++) under += fabs(CGRectGetMaxX(bounds[j])-edges[k]) < 0.01 && CGRectGetMinY(bounds[j]) > 53 && CGRectGetMaxY(bounds[j]) < 78;
            assert(under == 1);
        }
    }
    // Less of the road covered than by the readouts of v0.1.7 (308 by 150, 88 and 68).
    assert(RACE_W <= 308 && mod_race_h(1ull<<47) <= 126 && mod_race_h(2ull<<47) <= 82 && mod_race_h(3ull<<47) <= 50);
}
// What a row says is what is so. Its value is the text painted right after its label.
static NSString *valueOf(NSString *label) {
    for (unsigned i=0;i+1<n;i++) if ([said[i] isEqualToString:label]) return said[i+1];
    return @"(no such row)";
}
static void truth(void) {
    const u64 seat = 12ull<<56, on = 1ull<<22;
    const struct mod_race open = {(2ull<<60)|4502,0,0}, one = {(2ull<<60)|1|(6000ull<<20)|(6000ull<<40),1,0};
    const struct { u64 state, extra; struct mod_race race; BOOL effects; NSString *row, *value, *also[2], *never[2]; } rows[] = {
        {seat, 0, none, YES, @"First person", @"Off", {0}, {@"Unavailable",@"Waiting"}},
        {seat|on, 0, none, YES, @"First person", @"On", {0}, {@"Unavailable",@"Waiting"}},
        {seat|on, 1<<6, none, YES, @"First person", @"Pending", {@"Asked for. The game has not switched its camera yet."}, {@"Waiting",nil}},
        {seat|on, 1<<5, none, YES, @"First person", @"Waiting", {@"Asked for. The game has not switched its camera yet."}, {0}},
        {seat|(1<<23), 0, none, YES, @"First person", @"Unavailable", {@"The menu cannot switch the camera in this session."}, {0}},
        {23ull<<56, 0, none, NO, @"Color", @"Unavailable", {@"The picture effects did not load. The rest works."}, {@"Original"}},
        {3ull<<56, 0, none, YES, @"Clear lap times", @"No times yet", {@"Nothing is on the clock."}, {@"0 laps",@"0:00.00"}},
        {3ull<<56, 0, open, YES, @"Clear lap times", @"No full lap", {@"0:45.02",@"Erases the clock, last lap, best and gap."}, {0}},
        {3ull<<56, 0, one, YES, @"Clear lap times", @"1 lap", {@"1:00.00",@"0:00.01"}, {0}},
        {3ull<<56, 0, usual, YES, @"Clear lap times", @"3 laps", {@"1:22.30",@"+2.16"}, {0}},
        {1ull<<47, 0, none, YES, @"Race display", @"Laps + inputs", {@"Close the menu, then 7 starts the clock."}, {0}},
        {1ull<<47, 0, usual, YES, @"Race display", @"Laps + inputs", {@"Paused. Close the menu, then 7 or 8 resumes."}, {0}},
        {3ull<<47, 0, usual, YES, @"Race display", @"Inputs only", {@"Steering, gas and brake only. The lap keys are off."}, {0}},
        {4ull<<56, 0, none, YES, @"Reset handling", @"Already stock", {@"All seven Drive controls are stock."}, {0}},
        {(4ull<<56)|(4ull<<51)|(1ull<<35)|(2ull<<37), 0, none, YES, @"Reset handling", @"2 changed", {@"Custom",@"Puts all seven Drive controls back to stock."}, {0}},
        {27ull<<56, 0, none, YES, @"Reset all mods", @"Nothing changed", {@"Everything is as the game has it."}, {0}},
        {(27ull<<56)|(1ull<<51)|(1ull<<35)|(1ull<<37)|(1ull<<39)|on, 0, none, YES, @"Reset all mods", @"4 changed", {0}, {0}},
        {27ull<<56, 0, usual, YES, @"Reset all mods", @"Lap times", {0}, {@"Everything is as the game has it."}},
        {27ull<<56, 3, none, YES, @"Reset all mods", @"Nothing changed", {@"Everything is back to normal."}, {@"Everything is as the game has it."}},
        {0, 0, none, YES, @"Race display", @"Off", {@"Tab",@"Esc"}, {@"LB",@"L1"}},
        {0, 1<<3, none, YES, @"Race display", @"Off", {@"LB",@"A"}, {@"Tab",@"L1"}},
        {0, 2<<3, none, YES, @"Race display", @"Off", {@"L1",@"R1"}, {@"Tab",@"A"}},
    };
    for (int wide=0;wide<=1;wide++) for (unsigned i=0;i<sizeof rows/sizeof rows[0];i++) @autoreleasepool {
        paint(OPEN|rows[i].state,rows[i].extra,rows[i].race,rows[i].effects,wide);
        NSString *value = valueOf(rows[i].row);
        if (![value isEqualToString:rows[i].value]) {
            fprintf(stderr,"%s says %s, not %s\n",rows[i].row.UTF8String,value.UTF8String,rows[i].value.UTF8String);
            abort();
        }
        // On, Off, Unavailable, Waiting, a count: all of them end at the same place.
        for (unsigned k=0;k+1<n;k++) if ([said[k] isEqualToString:rows[i].row])
            assert(fabs(CGRectGetMaxX(bounds[k+1])-((wide ? MOD_WIDE_W-16 : MOD_W-18)-74)) < 0.01);
        for (int k=0;k<2;k++) {
            if (rows[i].also[k]) must(YES,rows[i].also[k],rows[i].row);
            if (rows[i].never[k]) must(NO,rows[i].never[k],rows[i].row);
        }
    }
}
int main(int argc, char **argv) {
    @autoreleasepool {
        const struct mod_race sessions[] = {none,usual,longest};
        for(int wide=0;wide<=1;wide++) for (u64 signs=0;signs<=2;signs++) {
            for (u64 row=0;row<MOD_ROWS;row++) {
                u64 state=OPEN|(row<<56);
                for(u64 v=0;v<MAX(1,mod_count[row]);v++) {
                    u64 word = state|(v<<mod_shift[row]);
                    assert(mod_value(word,row)==v);
                    for (int k=0;k<3;k++) paint(word,signs<<3,sessions[k],YES,wide);
                }
                paint(state,signs<<3,none,NO,wide);
            }
            for(u64 code=1;code<=MOD_VIEW_PENDING;code++) for (u64 row=0;row<MOD_ROWS;row+=9) paint(OPEN|(row<<56),code|(signs<<3),usual,YES,wide);
            paint(OPEN|(12ull<<56)|(1ull<<23),signs<<3,none,YES,wide);
            paint(OPEN|(12ull<<56)|(1ull<<22),(signs<<3)|(1<<5),none,NO,wide);
            // The highest value of every row at once, on every page.
            u64 full = OPEN;
            for (unsigned row=0;row<MOD_ROWS;row++) if (mod_count[row]) full |= (u64)(mod_count[row]-1)<<mod_shift[row];
            for (u64 page=0;page<5;page++) paint(full|((u64)mod_start[page]<<56),signs<<3,longest,YES,wide);
            paint(~0ull,signs<<3,longest,YES,wide);
            // Each live action adds one prompt. A pad also has one in the footer.
            const struct { u64 row, changes; struct mod_race race; } actions[] = {
                {3,0,usual}, {4,1ull<<35,none}, {27,1ull<<22,none},
            };
            for (unsigned i=0;i<3;i++) for (unsigned live=0;live<2;live++) {
                u64 state = OPEN|(actions[i].row<<56)|(live ? actions[i].changes : 0);
                paint(state,signs<<3,live ? actions[i].race : none,YES,wide);
                for (unsigned k=0;k<3;k++) assert(prompts[k] == (k == signs ? live+(signs != 0) : 0));
            }
            // Room between the keys, whichever signs are on them.
            CGContextRef c = mod_canvas(w,h);
            n = 0;
            assert(mod_keys(c,margin,w-margin,20,(unsigned)signs) >= 8);
            CGContextRelease(c);
        }
        assert(MOD_W*MOD_H < 480*524 && MOD_WIDE_W*MOD_WIDE_H < 606*352); // v0.1.7
        truth();
        stableNumbers();
        readout();
        for (unsigned code=MOD_VIEW_ON;code<=MOD_VIEW_PENDING;code++) {
            w = NOTE_W; h = NOTE_H; n = 0; margin = 0;
            CGContextRef c = mod_canvas(w,h);
            assert(c);
            mod_paint_note(c,code);
            NSString *label = code == MOD_VIEW_PENDING ? @"First person pending" : code == MOD_VIEW_ON ? @"First person on" : @"First person off";
            must(YES,label,@"note");
            assert(find(label)->size.width + 60 <= NOTE_W);
            assert(((uint8_t *)CGBitmapContextGetData(c))[3] == 0);
            CGContextRelease(c);
        }
        struct mod_race sample = {0};
        mod_menu_word = NULL;
        assert(!mod_race_sample(&sample));
        mod_menu_word = data;
        data[2] = 1;
        assert(!mod_race_sample(&sample));
        data[3] = 7; data[4] = 18; data[5] = 224; data[2] = 2;
        assert(mod_race_sample(&sample));
        assert(sample.clock==7 && sample.stats==18 && sample.inputs==224);
        const double windows[][2] = {{320,180},{640,360},{1152,648},{1024,768},{1280,720},{1920,1080},
            {2560,1440},{2560,1600},{3440,1440},{4112,2580},{5120,2880}};
        unsigned fits = 0;
        for(unsigned i=0;i<sizeof windows/sizeof windows[0];i++) {
            for(int d=1;d<=3;d++) {
                const double width = windows[i][0], height = windows[i][1];
                struct mod_layout panel = mod_fit(width,height,d);
                inside(panel,width,height);
                struct mod_layout note = mod_note_fit(width,height,d);
                inside(note,width,height);
                assert(note.y+note.h <= 0.12*height);
                for(u64 kind=1;kind<=3;kind++) for (u64 pos=0;pos<=2;pos++) {
                    struct mod_layout b = mod_race_fit(width,height,d,(kind<<47)|(pos<<49));
                    inside(b,width,height);
                    assert(note.y+note.h <= b.y || note.x+note.w <= b.x);
                    ++fits;
                }
            }
        }
        printf("F7 CPU layout passed for %u panels, %u readouts and %u fits\n",panels,cards,fits);
        if (argc == 2 && !strcmp(argv[1],"--time")) {
            // Not a check: how long one repaint holds the thread that shows the pictures.
            struct mod_race r = usual;
            r.clock = (r.clock & ~(3ull<<60)) | (1ull<<60);
            r.inputs = (3<<24)|(61<<16)|72;
            for (int what=0;what<2;what++) {
                const uint64_t t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                for (int k=0;k<200;k++) @autoreleasepool {
                    n = 0;
                    w = what ? RACE_W : MOD_W; h = what ? 126 : MOD_H; margin = 0;
                    CGContextRef c = mod_canvas(w,h);
                    if (what) { r.clock++; mod_paint_race(c,1ull<<47,r); }
                    else mod_paint(c,OPEN|((u64)(k%MOD_ROWS)<<56),0,usual,YES,NO);
                    CGContextRelease(c);
                }
                printf("%s: %.2f ms a repaint, checks included\n",what ? "readout" : "panel",(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-t)/200e6);
            }
        }
    }
}
OBJC
} > "$tmp/menu.m"
/usr/bin/clang -mmacosx-version-min=15.0 -O1 -fobjc-arc -Wall -Wno-unused-function \
    -framework Foundation -framework CoreGraphics -framework CoreText "$tmp/menu.m" -o "$tmp/menu"
ulimit -c 0
"$tmp/menu" "$@"
