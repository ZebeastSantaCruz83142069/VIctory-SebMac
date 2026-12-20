// VIctory Metal launcher for build 404.
// Home screen, quick mode switch, settings drawer, tools, session history
// and the measured builds table. Every game setting it offers is validated
// again by Player/Launch.command; with no changes the game runs the tested
// 404 profile byte for byte.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#include <errno.h>
#include <signal.h>
#include <sys/sysctl.h>
#import "Identity.h"

static const CGFloat sceneWidth=836, sceneHeight=526, barHeight=56, drawerWidth=392;
static NSString *const launcherVersion=@"2.3";

#pragma mark - Paths and processes

static NSString *root(void) { return [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Caches/victory-macos"]; }
static BOOL r7Picked(void);
static NSString *logDir(void) {
    if (r7Picked()) return [(NSProcessInfo.processInfo.environment[@"SEBMAC_RUNTIME"] ?:
        [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Application Support/VIctory-SebMac/runtime-dev"])
        stringByAppendingPathComponent:@"runs"];
    return [root() stringByAppendingPathComponent:@"builds/logs"]; }
static NSString *playerDir(void) { return [NSBundle.mainBundle.resourcePath stringByAppendingPathComponent:@"Player"]; }
static NSString *script(void) { return [playerDir() stringByAppendingPathComponent:@"Launch.command"]; }
static NSString *runtimeVersion(void) {
    NSString *v=[NSString stringWithContentsOfFile:[playerDir() stringByAppendingPathComponent:@"Support/VIctory Runtime/VERSION"] encoding:NSUTF8StringEncoding error:NULL];
    return [v stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet] ?: @"unknown";
}
static NSTask *task(NSString *exe, NSArray *args, NSPipe *pipe) {
    NSTask *p=[NSTask new];
    p.executableURL=[NSURL fileURLWithPath:exe];
    p.arguments=args;
    p.standardOutput=pipe;
    p.standardError=pipe;
    p.standardInput=NSFileHandle.fileHandleWithNullDevice;
    return p;
}
static NSString *readProcess(NSString *exe, NSArray *args, int *status) {
    NSPipe *pipe=[NSPipe pipe];
    NSTask *p=task(exe,args,pipe);
    NSError *e=nil;
    if (![p launchAndReturnError:&e]) { *status=126; return e.localizedDescription; }
    NSData *out=[pipe.fileHandleForReading readDataToEndOfFile];
    [p waitUntilExit];
    *status=p.terminationStatus;
    return [[NSString alloc] initWithData:out encoding:NSUTF8StringEncoding] ?: @"";
}

// An unrelated Wine process and a muted test must never steal focus. Only
// return a known interactive player that owns the matching log and lock.
static int currentPlayer(void) {
    NSString *path=[root() stringByAppendingPathComponent:@"harness/wine.lock/owner"];
    NSString *owner=[NSString stringWithContentsOfFile:path encoding:NSUTF8StringEncoding error:NULL];
    if (!owner || ![owner hasSuffix:@" game\n"]) return 0;
    int parent=owner.intValue,rc=0;
    if (parent<=1 || kill(parent,0)) return 0;
    NSString *ls=readProcess(@"/bin/ps",@[@"-A",@"-o",@"pid=,comm="],&rc);
    if (rc) return 0;
    NSString *prefix=[@"n" stringByAppendingString:[root() stringByAppendingString:@"/builds/logs/m1max24-"]];
    NSString *suffix=[NSString stringWithFormat:@"-%d.log",parent];
    for (NSString *line in [ls componentsSeparatedByString:@"\n"]) {
        if (![line containsString:@"C:\\VIctory\\vmetal-m1max24"] || ![line hasSuffix:@"\\victory-vm.exe"]) continue;
        int pid=line.intValue;
        if (pid<=1) continue;
        NSString *log=readProcess(@"/usr/sbin/lsof",@[@"-a",@"-p",@(pid).stringValue,@"-d",@"2",@"-Fn"],&rc);
        if (rc) continue;
        for (NSString *fd in [log componentsSeparatedByString:@"\n"])
            if ([fd hasPrefix:prefix] && [fd hasSuffix:suffix] && !kill(pid,0)) return pid;
    }
    return 0;
}

// The bottle lock the player script takes (play-local-metal.sh) and the test
// harness shares (wlock.sh). Like wlock.sh, a lock whose owner has exited while
// no Wine runs is stale: with clear set it is removed so Play is not blocked
// forever by a session that crashed before releasing it.
static NSString *lockPath(void) { return [root() stringByAppendingPathComponent:@"harness/wine.lock"]; }
static BOOL bottleBusy(BOOL clear) {
    NSString *lock=lockPath(), *ownerPath=[lock stringByAppendingPathComponent:@"owner"];
    NSDictionary *attr=[NSFileManager.defaultManager attributesOfItemAtPath:lock error:NULL];
    if (!attr) return NO;
    NSString *owner=[NSString stringWithContentsOfFile:ownerPath encoding:NSUTF8StringEncoding error:NULL];
    int pid=owner.intValue;
    BOOL stale=owner.length ? (pid>1 && kill(pid,0)!=0 && errno==ESRCH) : -attr.fileModificationDate.timeIntervalSinceNow>60;
    if (!stale) return YES;
    int rc=0;
    readProcess(@"/usr/bin/pgrep",@[@"-x",@"wine|wineserver|wine64|wine-preloader|wine64-preloader"],&rc);
    if (rc==0) return YES;
    if (clear) { unlink(ownerPath.fileSystemRepresentation); if (rmdir(lock.fileSystemRepresentation)) return YES; }
    return NO;
}

#pragma mark - Settings

typedef NS_ENUM(NSInteger, Mode) { ModeStable, ModePerformance, ModeFidelity };
static NSUserDefaults *prefs(void) { return NSUserDefaults.standardUserDefaults; }
static NSDictionary *testedDefaults(void) {
    return @{@"mode":@0,@"frameGen":@YES,@"upscaler":@0,@"sharpen":@0.48,@"shadowLift":@0.87,@"edgeAA":@3,
             @"hud":@YES,@"hudSize":@3,@"hudCenter":@YES,@"deadzone":@0.15,@"rumble":@NO,@"keyboardMouse":@YES,@"windowFill":@YES};
}
static void registerDefaults(void) {
    NSMutableDictionary *d=[testedDefaults() mutableCopy];
    [d addEntriesFromDictionary:@{@"afterExit":@0,@"autoPlay":@NO,@"readySound":@NO,@"build":@8}];
    [prefs() registerDefaults:d];
}
static NSString *fmt2(double v) { return [NSString stringWithFormat:@"%.2f",v]; }
static NSString *sharpenValue(double v) { v=MAX(0,MIN(1,v)); return v<.005 ? @"0" : v>.995 ? @"1" : fmt2(v); }
static NSString *liftValue(double g) { return g>=.995 ? @"0" : fmt2(MAX(.40,MIN(.99,g))); }
static NSString *deadzoneValue(double z) { z=MAX(0,MIN(.40,z)); return z<.005 ? @"0" : fmt2(z); }

// Only what differs from the tested profile is passed on.
static NSArray<NSString *> *overrides(void) {
    NSUserDefaults *d=prefs();
    NSMutableArray *o=[NSMutableArray new];
    NSInteger mode=[d integerForKey:@"mode"];
    if (mode==ModePerformance) [o addObjectsFromArray:@[@"VICTORY_RENDER_SCALE=0.53334",@"VICTORY_METALFX_SCENE_SCALE=1",@"VICTORY_METALFX_PREWARM=1024x576,1920x1080"]];
    if (mode==ModeFidelity) [o addObjectsFromArray:@[@"VICTORY_OUTPUT=2560x1440",@"VICTORY_RENDER_SCALE=0.5",@"VICTORY_METALFX_SCENE_SCALE=1",
        @"VICTORY_METALFX_PREWARM=1280x720,2560x1440",@"VICTORY_METAL_GPU_DETILE_KB=64",@"VICTORY_METAL_DETILE_MIXED=0"]];
    if (![d boolForKey:@"frameGen"]) [o addObject:@"VICTORY_METAL_FRAMEGEN=0"];
    NSInteger up=[d integerForKey:@"upscaler"];
    if (up==1) [o addObject:@"VICTORY_FIDELITYFX_METALFX=spatial"];
    if (up==2) [o addObject:@"VICTORY_FIDELITYFX_METALFX=bilinear"];
    NSString *v=sharpenValue([d doubleForKey:@"sharpen"]);
    if (![v isEqual:@"0.48"]) [o addObject:[@"VICTORY_METAL_SHARPEN=" stringByAppendingString:v]];
    v=liftValue([d doubleForKey:@"shadowLift"]);
    if (![v isEqual:@"0.87"]) [o addObject:[@"VICTORY_METAL_SHADOWS=" stringByAppendingString:v]];
    NSInteger edge=MAX(0,MIN(4,[d integerForKey:@"edgeAA"]));
    if (edge!=3) [o addObject:[NSString stringWithFormat:@"VICTORY_METAL_EDGE_AA=%ld",(long)edge]];
    if (![d boolForKey:@"hud"]) [o addObject:@"VICTORY_METAL_FPS_OVERLAY=0"];
    NSInteger hs=MAX(1,MIN(6,[d integerForKey:@"hudSize"]));
    if (hs!=3) [o addObject:[NSString stringWithFormat:@"VICTORY_METAL_HUD_SCALE=%ld",(long)hs]];
    if (![d boolForKey:@"hudCenter"]) [o addObject:@"VICTORY_METAL_HUD_CENTER=0"];
    v=deadzoneValue([d doubleForKey:@"deadzone"]);
    if (![v isEqual:@"0.15"]) [o addObject:[@"VICTORY_STICK_DEADZONE=" stringByAppendingString:v]];
    if ([d boolForKey:@"rumble"]) [o addObject:@"VICTORY_PAD_RUMBLE=1"];
    if (![d boolForKey:@"keyboardMouse"]) [o addObjectsFromArray:@[@"VICTORY_HOST_KEYS=0",@"VICTORY_MOUSE_PAD=0"]];
    if (![d boolForKey:@"windowFill"]) [o addObject:@"VICTORY_WINDOW_FILL=0"];
    return o;
}
static BOOL isTested(void) { return overrides().count==0; }
static NSInteger currentMode(void) { return MAX(0,MIN(2,[prefs() integerForKey:@"mode"])); }
static NSString *modeName(NSInteger m) { return @[@"Stable",@"Performance",@"Fidelity"][m]; }
static NSString *modeResolution(NSInteger m) { return @[@"720p → 1080p",@"576p → 1080p",@"720p → 1440p"][m]; }
static NSString *upscalerName(void) { return @[@"MetalFX temporal",@"MetalFX spatial",@"Bilinear"][MAX(0,MIN(2,[prefs() integerForKey:@"upscaler"]))]; }
// Keep saved tags stable. The retired entries are hidden and fall back to R7.
static NSArray<NSString *> *buildTitles(void) {
    return @[@"Build 404", @"Zver (experimental)", @"Zver R1", @"Zver R2", @"Zver R3", @"Zver R4", @"Zver R5", @"Zver R6", @"VIctory-SebMac 1.0.0 (R7)"];
}
static BOOL validBuild(NSInteger index) { return (index==5 || index==6 || index==7 || index==8) && index<(NSInteger)buildTitles().count; }
static NSInteger buildShown=-1;
static NSInteger buildIndex(void) {
    NSInteger b=buildShown>=0 ? buildShown : [prefs() integerForKey:@"build"];
    return validBuild(b) ? b : 8;
}
static BOOL zverPicked(void) { return buildIndex()!=0; }
static BOOL r7Picked(void) { return buildIndex()==8; }
static NSString *r7Script(void) {
    return [NSBundle.mainBundle pathForResource:@"ZverR7" ofType:@"sh"];
}
static NSTask *r7Task(NSPipe *pipe, BOOL dry) {
    NSTask *p=task(@"/bin/sh",@[r7Script()],pipe);
    NSMutableDictionary *env=[NSProcessInfo.processInfo.environment mutableCopy];
    for (NSString *k in env.allKeys)
        if ([k hasPrefix:@"VICTORY_"] || [k hasPrefix:@"WINE"] || [k hasPrefix:@"FORJAVI_"] ||
            [k hasPrefix:@"MTL_"] || [k hasPrefix:@"ZV_"]) [env removeObjectForKey:k];
    env[@"FORJAVI_DRY_RUN"]=dry ? @"1" : @"0";
    p.environment=env;
    return p;
}
static BOOL r6Picked(void) { return buildIndex()==7; }
static BOOL r5Picked(void) { return buildIndex()==6; }
static BOOL r4Picked(void) { return buildIndex()==5; }
static BOOL r3Picked(void) { return buildIndex()==4; }
static BOOL r2Picked(void) { return buildIndex()==3; }
static BOOL r1Picked(void) { return buildIndex()>=2; }
static NSString *buildName(void) { return r7Picked()?@"1.0.0 (R7)":r6Picked()?@"Zver R6":r5Picked()?@"Zver R5":r4Picked()?@"Zver R4":r3Picked()?@"Zver R3":r2Picked()?@"Zver R2":r1Picked()?@"Zver R1":zverPicked()?@"Zver":@"Build 404"; }
static NSString *const r1Profile=@"R1 and R2 use MetalFX temporal at 1080p and 2× motion-vector frame generation. Both share Zver saves. R2 adds SIMD mesh preparation and paired presentation. Select Zver (experimental) to switch back. Build 404 settings do not apply.";
static NSString *const zverProfile=@"Zver is experimental and has its own fixed profile: it renders 1280×720 and upscales to 1920×1080 with MetalFX temporal, with 2× frame generation from the game's motion vectors. It keeps its own saves. The modes and settings here are build 404's and do not change it.";
static NSString *const r3Profile=@"R3 builds on R2: MetalFX temporal at 1080p, 2× motion-vector frame generation and paired presentation. It shares Zver saves and has a shader cache of its own. Pick Zver R2 to go back. Build 404 settings do not apply.";
static NSString *zverText(void) { return r7Picked()?@"VIctory-SebMac 1.0.0 (R7) · Release candidate. Full screen, 1080p MetalFX with frame generation. First play copies the local seed once. Later R7 saves stay separate.":r6Picked()?@"R6 focuses on stable object visibility during movement. Full screen, 1080p MetalFX and 2× frame generation. Shares saves with R4 and R5.":r5Picked()?@"R5 improves object visibility and detail transitions. Full screen, 1080p MetalFX and 2× frame generation. Shares Zver saves with R4.":r4Picked()?@"R4 uses cached textures during streaming and stabilizes motion in generated frames. MetalFX temporal at 1080p with 2× frame generation. Zver saves are shared. Select Zver R3 to switch back.":r3Picked()?r3Profile:r1Picked()?r1Profile:zverProfile; }
static NSArray<NSString *> *chips(void) {
    if (zverPicked()) return @[@"720p → 1080p",@"MetalFX temporal",@"2× Frame Generation"];
    return @[modeResolution(currentMode()),upscalerName(),[prefs() boolForKey:@"frameGen"] ? @"2× Frame Generation" : @"Native frames"];
}
static NSString *modeDescription(NSInteger m) {
    return @[@"The tested 404 profile. Renders 1280×720 and upscales to 1920×1080 with MetalFX. Renders faster than 403 on the same scripted drive, with fewer slow frames. Long display pauses are unchanged.",
             @"Renders 1024×576 and upscales to 1080p. Earlier builds ran about 14% faster this way, with a softer image. Not yet measured on 404.",
             @"Renders 1280×720 and upscales to 2560×1440 for large displays. On the 378 engine that 404 uses it measured about 28% slower than 1080p."][m];
}

#pragma mark - Sessions

@interface Session : NSObject
@property(copy) NSString *path, *version;
@property(strong) NSDate *start;
@property NSTimeInterval duration;
@property int status;      // -1 when the log has no end line
@property double fps;      // median game FPS in the world, 0 when menus only
@end
@implementation Session @end

static double numberAfter(const char *s, const char *end) {
    char buf[32]; size_t n=0;
    while (s<end && n<sizeof buf-1 && (isdigit((unsigned char)*s) || *s=='.')) buf[n++]=*s++;
    buf[n]=0; return n ? atof(buf) : -1;
}
static Session *parseSession(NSString *path) {
    NSString *base=path.lastPathComponent;
    if ([base hasSuffix:@"_r7.log"]) base=[@"r7-" stringByAppendingString:[base stringByReplacingOccurrencesOfString:@"_" withString:@"-"]];
    NSArray *parts=[base componentsSeparatedByString:@"-"];
    if (parts.count<4) return nil;
    static NSDateFormatter *df;
    if (!df) { df=[NSDateFormatter new]; df.locale=[NSLocale localeWithLocaleIdentifier:@"en_US_POSIX"]; df.dateFormat=@"yyyyMMdd-HHmmss"; }
    NSDate *start=[df dateFromString:[NSString stringWithFormat:@"%@-%@",parts[1],parts[2]]];
    NSData *data=[NSData dataWithContentsOfFile:path options:NSDataReadingMappedIfSafe error:NULL];
    if (!start || !data) return nil;
    const char *b=data.bytes, *end=b+data.length;
    Session *s=[Session new];
    s.path=path; s.start=start; s.status=-1; s.version=@"";
    const char *nl=memchr(b,'\n',MIN(data.length,256));
    if (nl && data.length>2 && b[0]=='#') s.version=[[NSString alloc] initWithBytes:b+2 length:nl-b-2 encoding:NSUTF8StringEncoding] ?: @"";
    static const char key[]="metal frame summary frame=";
    NSMutableData *vals=[NSMutableData new];
    for (const char *p=b; (p=memmem(p,end-p,key,sizeof key-1)); ) {
        const char *le=memchr(p,'\n',end-p) ?: end;
        const char *f=memmem(p,le-p," fps=",5), *g=memmem(p,le-p," gpu_ms=",8);
        double fps=f ? numberAfter(f+5,le) : -1, gpu=g ? numberAfter(g+8,le) : -1;
        if (fps>0 && gpu>=20) [vals appendBytes:&fps length:sizeof fps];
        p=le;
    }
    NSUInteger n=vals.length/sizeof(double);
    if (n) {
        double *v=vals.mutableBytes;
        qsort_b(v,n,sizeof(double),^int(const void *a,const void *c){ double x=*(const double *)a,y=*(const double *)c; return x<y?-1:x>y; });
        s.fps=n%2 ? v[n/2] : (v[n/2-1]+v[n/2])/2;
    }
    const char *tail=data.length>8192 ? end-8192 : b, *last=NULL;
    for (const char *p=tail; (p=memmem(p,end-p,"# ended ",8)); p+=8) last=p;
    NSDate *stop=nil;
    if (last) {
        int h=0,m=0,sec=0,rc=-1;
        char line[96]={0};
        memcpy(line,last,MIN((size_t)(end-last),sizeof line-1));
        if (sscanf(line,"# ended %d:%d:%d status %d",&h,&m,&sec,&rc)>=3) {
            s.status=rc;
            NSCalendar *cal=NSCalendar.currentCalendar;
            stop=[cal dateBySettingHour:h minute:m second:sec ofDate:start options:0];
            if ([stop compare:start]==NSOrderedAscending) stop=[stop dateByAddingTimeInterval:86400];
        }
    }
    if (!stop) stop=[[NSFileManager.defaultManager attributesOfItemAtPath:path error:NULL] fileModificationDate] ?: start;
    s.duration=MAX(0,[stop timeIntervalSinceDate:start]);
    return s;
}
static NSArray<NSString *> *logPaths(NSUInteger limit) {
    NSString *directory=logDir();
    NSPredicate *match=[directory hasSuffix:@"1.0.0-R7/runs"] ?
        [NSPredicate predicateWithFormat:@"SELF MATCHES '[0-9]{8}_[0-9]{6}_.*_r7[.]log'"] :
        [NSPredicate predicateWithFormat:@"SELF BEGINSWITH 'm1max24-' AND SELF ENDSWITH '.log'"];
    NSArray *names=[[NSFileManager.defaultManager contentsOfDirectoryAtPath:directory error:NULL] filteredArrayUsingPredicate:match];
    names=[[names sortedArrayUsingSelector:@selector(compare:)] reverseObjectEnumerator].allObjects;
    NSMutableArray *out=[NSMutableArray new];
    for (NSString *n in names) { if (out.count>=limit) break; [out addObject:[directory stringByAppendingPathComponent:n]]; }
    return out;
}
static NSString *durationText(NSTimeInterval t) {
    long m=lround(t/60);
    if (m<1) return @"under a minute";
    if (m<60) return [NSString stringWithFormat:@"%ld min",m];
    return [NSString stringWithFormat:@"%ld h %ld min",m/60,m%60];
}
static NSString *sessionLine(Session *s) {
    NSString *fps=s.fps>0 ? [NSString stringWithFormat:@"%.1f FPS in the world",s.fps] : @"menus only";
    return [NSString stringWithFormat:@"%@ · %@",durationText(s.duration),fps];
}
static NSString *tailOf(NSString *path, NSUInteger bytes) {
    NSFileHandle *f=[NSFileHandle fileHandleForReadingAtPath:path];
    if (!f) return @"";
    unsigned long long n=[f seekToEndOfFile];
    [f seekToFileOffset:n>bytes ? n-bytes : 0];
    NSData *d=[f readDataToEndOfFile]; [f closeFile];
    return [[NSString alloc] initWithData:d encoding:NSISOLatin1StringEncoding] ?: @"";
}

#pragma mark - Drawing helpers

static NSDictionary *attrs(CGFloat size, NSFontWeight weight, NSColor *col, CGFloat tracking) {
    return @{NSForegroundColorAttributeName:col,NSFontAttributeName:[NSFont systemFontOfSize:size weight:weight],NSKernAttributeName:@(tracking)};
}
static void centered(NSString *s,NSDictionary *a,CGFloat x,CGFloat y) {
    NSSize sz=[s sizeWithAttributes:a];
    [s drawAtPoint:NSMakePoint(round((x-sz.width/2)*2)/2, round((y-sz.height/2)*2)/2) withAttributes:a];
}
static NSBezierPath *pill(NSRect r) { return [NSBezierPath bezierPathWithRoundedRect:r xRadius:r.size.height*.5 yRadius:r.size.height*.5]; }
static NSImage *symbol(NSString *name,CGFloat size,NSColor *color) {
    NSImage *original=[NSImage imageWithSystemSymbolName:name accessibilityDescription:nil];
    if (!original) return nil;
    NSImage *mark=[original imageWithSymbolConfiguration:[NSImageSymbolConfiguration configurationWithPointSize:size weight:NSFontWeightMedium]];
    return [NSImage imageWithSize:mark.size flipped:NO drawingHandler:^BOOL(NSRect r) {
        [mark drawInRect:r];
        [color setFill]; NSRectFillUsingOperation(r, NSCompositingOperationSourceIn);
        return YES;
    }];
}
static NSTextField *label(NSString *s, CGFloat size, NSFontWeight w, NSColor *c) {
    NSTextField *t=[NSTextField labelWithString:s ?: @""];
    t.font=[NSFont systemFontOfSize:size weight:w]; t.textColor=c;
    return t;
}
static CGFloat textHeight(NSString *s, NSFont *f, CGFloat width) {
    return ceil([s boundingRectWithSize:NSMakeSize(width-4,CGFLOAT_MAX) options:NSStringDrawingUsesLineFragmentOrigin|NSStringDrawingUsesFontLeading attributes:@{NSFontAttributeName:f}].size.height)+2;
}

#pragma mark - Controls

@interface ActionButton : NSButton
@property BOOL hovered, compact;
@property(strong) NSImage *icon;
@property(strong) NSTrackingArea *area;
@end
@implementation ActionButton
- (instancetype)initWithFrame:(NSRect)r {
    if ((self=[super initWithFrame:r])) { self.bordered=NO; self.focusRingType=NSFocusRingTypeExterior; [self setButtonType:NSButtonTypeMomentaryChange]; }
    return self;
}
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.area) [self removeTrackingArea:self.area];
    self.area=[[NSTrackingArea alloc] initWithRect:NSZeroRect options:NSTrackingMouseEnteredAndExited|NSTrackingActiveInKeyWindow|NSTrackingInVisibleRect owner:self userInfo:nil];
    [self addTrackingArea:self.area];
}
- (void)mouseEntered:(NSEvent *)e { (void)e; self.hovered=self.enabled; [self setNeedsDisplay:YES]; }
- (void)mouseExited:(NSEvent *)e { (void)e; self.hovered=NO; [self setNeedsDisplay:YES]; }
- (void)resetCursorRects { if (self.enabled) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)setEnabled:(BOOL)on {
    [super setEnabled:on];
    if (!on) self.hovered=NO;
    [self setNeedsDisplay:YES]; [self.window invalidateCursorRectsForView:self];
}
- (void)drawFocusRingMask { [pill(self.bounds) fill]; }
- (NSRect)focusRingMaskBounds { return self.bounds; }
- (void)drawRect:(NSRect)rect {
    (void)rect;
    BOOL down=self.cell.isHighlighted;
    NSRect r=self.bounds;
    if (self.compact) {
        CGFloat a=!self.enabled?.32:self.hovered?1:.83;
        if (self.enabled && (self.hovered || down)) { [ink(0xffffff,down?.19:.09) setFill]; [pill(r) fill]; }
        if (self.icon) {
            NSSize s=self.icon.size;
            [self.icon drawInRect:NSMakeRect(round(NSMidX(r)-s.width/2),round(NSMidY(r)-s.height/2),s.width,s.height) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:a];
            return;
        }
        [ink(0xfffcff,a) setFill];
        for (int k=-1;k<=1;k++) [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(NSMidX(r)-1.6+k*6.1,NSMidY(r)-1.6,3.2,3.2)] fill];
        return;
    }
    if (down) r=NSInsetRect(r,2,1);
    [ink(down?0xf3cfd0:(self.hovered?0xffe1c1:0xfff6ed),self.enabled?1:.5) setFill];
    [pill(r) fill];
    NSDictionary *a=attrs(18,NSFontWeightBold,ink(0x171020,1),-.3);
    CGFloat mid=NSMidY(r), left=NSMidX(r)-([self.title sizeWithAttributes:a].width+25)*.5;
    NSBezierPath *p=NSBezierPath.bezierPath;
    [p moveToPoint:NSMakePoint(left+1,mid-6.3)]; [p lineToPoint:NSMakePoint(left+12.3,mid)]; [p lineToPoint:NSMakePoint(left+1,mid+6.3)];
    [p closePath]; p.lineJoinStyle=NSLineJoinStyleRound; p.lineWidth=2.5;
    [ink(0x171020,1) setFill]; [ink(0x171020,1) setStroke]; [p fill]; [p stroke];
    centered(self.title,a,NSMidX(r)+12,mid);
}
@end

// Three-way pill under Play: Stable / Performance / Fidelity.
@interface ModeSwitch : NSControl
@property NSInteger selected, hover;
@property(strong) NSTrackingArea *area;
- (void)step:(NSInteger)by;
@end
@implementation ModeSwitch
- (instancetype)initWithFrame:(NSRect)r { if ((self=[super initWithFrame:r])) { _hover=-1; self.toolTip=@"Graphics mode (⌘1, ⌘2, ⌘3)"; } return self; }
- (void)setEnabled:(BOOL)on { [super setEnabled:on]; if (!on) self.hover=-1; [self setNeedsDisplay:YES]; [self.window invalidateCursorRectsForView:self]; }
// With Keyboard Navigation on, Tab reaches the switch and the arrows move it.
- (BOOL)acceptsFirstResponder { return self.enabled && NSApp.isFullKeyboardAccessEnabled; }
- (BOOL)canBecomeKeyView { return self.acceptsFirstResponder; }
- (void)drawFocusRingMask { [pill(self.bounds) fill]; }
- (NSRect)focusRingMaskBounds { return self.bounds; }
- (void)step:(NSInteger)by {
    NSInteger i=MAX(0,MIN(2,self.selected+by));
    if (!self.enabled || i==self.selected) { NSBeep(); return; }
    self.selected=i; [self setNeedsDisplay:YES]; [self sendAction:self.action to:self.target];
}
- (void)moveLeft:(id)sender { (void)sender; [self step:-1]; }
- (void)moveRight:(id)sender { (void)sender; [self step:1]; }
- (void)keyDown:(NSEvent *)e { [self interpretKeyEvents:@[e]]; }
- (BOOL)accessibilityPerformIncrement { [self step:1]; return YES; }
- (BOOL)accessibilityPerformDecrement { [self step:-1]; return YES; }
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.area) [self removeTrackingArea:self.area];
    self.area=[[NSTrackingArea alloc] initWithRect:NSZeroRect options:NSTrackingMouseMoved|NSTrackingMouseEnteredAndExited|NSTrackingActiveInKeyWindow|NSTrackingInVisibleRect owner:self userInfo:nil];
    [self addTrackingArea:self.area];
}
- (NSInteger)indexAt:(NSEvent *)e { NSPoint p=[self convertPoint:e.locationInWindow fromView:nil]; return MAX(0,MIN(2,(NSInteger)(p.x/(NSWidth(self.bounds)/3)))); }
- (void)mouseMoved:(NSEvent *)e { self.hover=[self indexAt:e]; [self setNeedsDisplay:YES]; }
- (void)mouseExited:(NSEvent *)e { (void)e; self.hover=-1; [self setNeedsDisplay:YES]; }
- (void)resetCursorRects { if (self.enabled) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)mouseDown:(NSEvent *)e {
    if (!self.enabled) return;
    NSInteger i=[self indexAt:e];
    if (i!=self.selected) { self.selected=i; [self setNeedsDisplay:YES]; [self sendAction:self.action to:self.target]; }
}
- (BOOL)isAccessibilityElement { return YES; }
- (NSAccessibilityRole)accessibilityRole { return NSAccessibilityRadioGroupRole; }
- (NSString *)accessibilityLabel { return @"Graphics mode"; }
- (id)accessibilityValue { return modeName(self.selected); }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSRect r=NSInsetRect(self.bounds,.5,.5);
    CGFloat a=self.enabled?1:.45, w=NSWidth(self.bounds)/3;
    [ink(0x0b071c,.58*a) setFill]; [pill(r) fill];
    [ink(0xffffff,.16*a) setStroke]; [pill(r) stroke];
    CGFloat size=12;
    while (size>9 && [@"Performance" sizeWithAttributes:attrs(size,NSFontWeightSemibold,NSColor.whiteColor,0)].width>w-12) size-=.5;
    for (NSInteger i=0;i<3;i++) {
        NSRect seg=NSInsetRect(NSMakeRect(i*w,0,w,NSHeight(self.bounds)),2.5,2.5);
        BOOL on=i==self.selected;
        if (on) { [ink(0xfff6ed,.95*a) setFill]; [pill(seg) fill]; }
        else if (i==self.hover && self.enabled) { [ink(0xffffff,.09) setFill]; [pill(seg) fill]; }
        centered(modeName(i),attrs(size,NSFontWeightSemibold,on?ink(0x171020,a):ink(0xfffcff,(i==self.hover?.98:.8)*a),0),NSMidX(seg),NSMidY(seg));
    }
}
@end

// The bottom bar offers R4 through R7.
// It opens a menu of the builds; Play starts the one picked.
@interface BuildButton : NSButton
@property BOOL hovered;
@property(strong) NSTrackingArea *area;
@end
@implementation BuildButton
- (instancetype)initWithFrame:(NSRect)r {
    if ((self=[super initWithFrame:r])) { self.bordered=NO; self.title=@""; self.focusRingType=NSFocusRingTypeExterior; [self setButtonType:NSButtonTypeMomentaryChange]; }
    return self;
}
- (NSDictionary *)textAttrs { return attrs(13,NSFontWeightMedium,ink(0xbdb8cd,self.enabled?.96:.45),.1); }
- (CGFloat)preferredWidth { return ceil([buildName() sizeWithAttributes:self.textAttrs].width)+8+5+9+8; }
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.area) [self removeTrackingArea:self.area];
    self.area=[[NSTrackingArea alloc] initWithRect:NSZeroRect options:NSTrackingMouseEnteredAndExited|NSTrackingActiveInKeyWindow|NSTrackingInVisibleRect owner:self userInfo:nil];
    [self addTrackingArea:self.area];
}
- (void)mouseEntered:(NSEvent *)e { (void)e; self.hovered=self.enabled; [self setNeedsDisplay:YES]; }
- (void)mouseExited:(NSEvent *)e { (void)e; self.hovered=NO; [self setNeedsDisplay:YES]; }
- (void)resetCursorRects { if (self.enabled) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)setEnabled:(BOOL)on { [super setEnabled:on]; if (!on) self.hovered=NO; [self setNeedsDisplay:YES]; [self.window invalidateCursorRectsForView:self]; }
- (void)drawFocusRingMask { [[NSBezierPath bezierPathWithRoundedRect:self.bounds xRadius:7 yRadius:7] fill]; }
- (NSRect)focusRingMaskBounds { return self.bounds; }
- (NSString *)accessibilityLabel { return @"Build"; }
- (id)accessibilityValue { return buildName(); }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSRect r=self.bounds;
    if (self.enabled && (self.hovered || self.cell.isHighlighted)) {
        [ink(0xffffff,self.cell.isHighlighted?.16:.08) setFill];
        [[NSBezierPath bezierPathWithRoundedRect:r xRadius:7 yRadius:7] fill];
    }
    NSDictionary *a=self.textAttrs;
    NSString *t=buildName();
    NSSize s=[t sizeWithAttributes:a];
    [t drawAtPoint:NSMakePoint(8,round(NSMidY(r)-s.height/2)) withAttributes:a];
    NSImage *chev=symbol(@"chevron.up.chevron.down",9,ink(0xbdb8cd,1));
    NSRect at=NSMakeRect(8+ceil(s.width)+5,round(NSMidY(r)-chev.size.height/2),chev.size.width,chev.size.height);
    [chev drawInRect:at fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:self.enabled?.8:.35 respectFlipped:YES hints:nil];
}
@end

// A clickable status pill in the bottom bar: tested or custom settings.
@interface PillButton : NSButton
@property BOOL tested;
@end
@implementation PillButton
- (instancetype)initWithFrame:(NSRect)r { if ((self=[super initWithFrame:r])) { self.bordered=NO; [self setButtonType:NSButtonTypeMomentaryChange]; } return self; }
- (NSString *)text { return self.tested ? @"Tested settings" : @"Custom settings"; }
- (CGFloat)preferredWidth { return ceil([self.text sizeWithAttributes:attrs(12,NSFontWeightSemibold,NSColor.whiteColor,0)].width)+40; }
- (void)resetCursorRects { if (self.enabled) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)setEnabled:(BOOL)on { [super setEnabled:on]; [self setNeedsDisplay:YES]; [self.window invalidateCursorRectsForView:self]; }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    unsigned c=self.tested?0x9ff0c0:0xffc27a;
    CGFloat k=self.enabled?1:.5;
    NSRect r=NSInsetRect(self.bounds,.5,.5);
    [ink(c,(self.cell.isHighlighted?.24:.13)*k) setFill]; [pill(r) fill];
    [ink(c,.32*k) setStroke]; [pill(r) stroke];
    NSImage *mark=symbol(self.tested?@"checkmark.seal.fill":@"slider.horizontal.3",11,ink(c,1));
    [mark drawAtPoint:NSMakePoint(11,round(NSMidY(r)-mark.size.height/2)) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:k];
    NSDictionary *a=attrs(12,NSFontWeightSemibold,ink(c,k),0);
    NSSize s=[self.text sizeWithAttributes:a];
    [self.text drawAtPoint:NSMakePoint(29,round(NSMidY(r)-s.height/2)) withAttributes:a];
}
@end

// Preset card in the settings drawer.
@interface ModeCard : NSControl
@property NSInteger mode;
@property BOOL chosen, hovered;
@property(strong) NSTrackingArea *area;
@end
@implementation ModeCard
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.area) [self removeTrackingArea:self.area];
    self.area=[[NSTrackingArea alloc] initWithRect:NSZeroRect options:NSTrackingMouseEnteredAndExited|NSTrackingActiveInKeyWindow|NSTrackingInVisibleRect owner:self userInfo:nil];
    [self addTrackingArea:self.area];
}
- (void)mouseEntered:(NSEvent *)e { (void)e; self.hovered=YES; [self setNeedsDisplay:YES]; }
- (void)mouseExited:(NSEvent *)e { (void)e; self.hovered=NO; [self setNeedsDisplay:YES]; }
- (void)mouseDown:(NSEvent *)e { (void)e; if (self.enabled) [self sendAction:self.action to:self.target]; }
- (void)resetCursorRects { if (self.enabled) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (BOOL)isAccessibilityElement { return YES; }
- (NSAccessibilityRole)accessibilityRole { return NSAccessibilityRadioButtonRole; }
- (NSString *)accessibilityLabel { return [NSString stringWithFormat:@"%@ mode, %@",modeName(self.mode),modeResolution(self.mode)]; }
- (id)accessibilityValue { return @(self.chosen); }
- (BOOL)accessibilityPerformPress { if (self.enabled) [self sendAction:self.action to:self.target]; return self.enabled; }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSRect r=NSInsetRect(self.bounds,1,1);
    NSBezierPath *p=[NSBezierPath bezierPathWithRoundedRect:r xRadius:12 yRadius:12];
    [ink(0xffffff,self.chosen?.11:self.hovered?.075:.045) setFill]; [p fill];
    if (self.chosen) {
        [NSGraphicsContext saveGraphicsState];
        NSBezierPath *ring=[NSBezierPath bezierPathWithRoundedRect:r xRadius:12 yRadius:12];
        [ring appendBezierPath:[[NSBezierPath bezierPathWithRoundedRect:NSInsetRect(r,1.6,1.6) xRadius:10.6 yRadius:10.6] bezierPathByReversingPath]];
        [ring addClip];
        [[[NSGradient alloc] initWithColors:@[ink(0xe24cad,1),ink(0xff676f,1),ink(0xffae6b,1)]] drawInRect:r angle:0];
        [NSGraphicsContext restoreGraphicsState];
    } else { [ink(0xffffff,.10) setStroke]; [p stroke]; }
    NSArray *icons=@[@"checkmark.shield.fill",@"hare.fill",@"sparkles"];
    unsigned colors[]={0x9ff0c0,0x8fd3ff,0xd9b2ff};
    NSImage *icon=symbol(icons[self.mode],15,ink(colors[self.mode],1));
    CGFloat top=NSMaxY(self.bounds);
    [icon drawAtPoint:NSMakePoint(13,top-14-icon.size.height) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:1];
    [modeName(self.mode) drawAtPoint:NSMakePoint(13,top-48) withAttributes:attrs(13,NSFontWeightSemibold,ink(0xfffaf5,1),0)];
    [modeResolution(self.mode) drawAtPoint:NSMakePoint(13,top-65) withAttributes:attrs(10.5,NSFontWeightMedium,ink(0xffffff,.58),0)];
    NSString *badge=@[@"Tested",@"Faster",@"Sharper"][self.mode];
    NSDictionary *ba=attrs(9.5,NSFontWeightBold,ink(colors[self.mode],1),.4);
    NSSize bs=[badge.uppercaseString sizeWithAttributes:ba];
    NSRect br=NSMakeRect(12,8,bs.width+14,15);
    [ink(colors[self.mode],.15) setFill]; [pill(br) fill];
    [badge.uppercaseString drawAtPoint:NSMakePoint(19,br.origin.y+(15-bs.height)/2) withAttributes:ba];
}
@end

@interface Toast : NSView
@property(copy) NSString *text;
@end
@implementation Toast
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    [ink(0x171020,.92) setFill]; [pill(self.bounds) fill];
    [ink(0xffffff,.16) setStroke]; [pill(NSInsetRect(self.bounds,.5,.5)) stroke];
    centered(self.text,attrs(12.5,NSFontWeightSemibold,ink(0xfff8f2,1),0),NSMidX(self.bounds),NSMidY(self.bounds));
}
@end

@interface FormView : NSView @end
@implementation FormView - (BOOL)isFlipped { return YES; } @end

@interface Drawer : NSView @end
@implementation Drawer
- (BOOL)isOpaque { return NO; }
- (void)mouseDown:(NSEvent *)e { (void)e; } // keep clicks off the window drag
- (BOOL)mouseDownCanMoveWindow { return NO; }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    [ink(0x110c1c,.955) setFill]; NSRectFillUsingOperation(self.bounds,NSCompositingOperationSourceOver);
    NSGradient *glow=[[NSGradient alloc] initWithStartingColor:ink(0xe24cad,.13) endingColor:ink(0xe24cad,0)];
    [glow drawFromCenter:NSMakePoint(NSMaxX(self.bounds),NSMaxY(self.bounds)) radius:0 toCenter:NSMakePoint(NSMaxX(self.bounds),NSMaxY(self.bounds)) radius:260 options:0];
    [ink(0xffe9d8,.12) setFill]; NSRectFillUsingOperation(NSMakeRect(0,0,1,NSHeight(self.bounds)),NSCompositingOperationSourceOver);
    [ink(0xffffff,.07) setFill]; NSRectFillUsingOperation(NSMakeRect(1,57,NSWidth(self.bounds)-1,1),NSCompositingOperationSourceOver);
}
@end

// The measured builds, drawn as one table.
@interface BuildsTable : NSView
@property(strong) NSArray<NSDictionary *> *rows;
@end
@implementation BuildsTable
- (BOOL)isFlipped { return YES; }
- (void)layoutTips {
    [self removeAllToolTips];
    [self.rows enumerateObjectsUsingBlock:^(NSDictionary *row, NSUInteger i, BOOL *stop) {
        (void)stop;
        NSString *note=row[@"note"];
        NSString *tip=[NSString stringWithFormat:@"Build %@: %@ drive%@, median %@ FPS, best %@ FPS.%@%@",row[@"build"],row[@"drives"],[row[@"drives"] intValue]==1?@"":@"s",row[@"fps"],row[@"best"],note.length?@" ":@"",note];
        [self addToolTipRect:NSMakeRect(0,24+i*26,NSWidth(self.bounds),26) owner:tip userData:NULL];
    }];
}
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSDictionary *h=attrs(10,NSFontWeightBold,ink(0xffffff,.45),.6);
    CGFloat W=NSWidth(self.bounds);
    void (^right)(NSString *, NSDictionary *, CGFloat, CGFloat)=^(NSString *s, NSDictionary *a, CGFloat x, CGFloat y) {
        [s drawAtPoint:NSMakePoint(x-[s sizeWithAttributes:a].width,y) withAttributes:a];
    };
    [@"#" drawAtPoint:NSMakePoint(8,5) withAttributes:h];
    [@"BUILD" drawAtPoint:NSMakePoint(34,5) withAttributes:h];
    right(@"DRIVES",h,168,5); right(@"FPS",h,218,5); right(@"WORST",h,280,5); right(@"PAUSES",h,W-8,5);
    [self.rows enumerateObjectsUsingBlock:^(NSDictionary *row, NSUInteger i, BOOL *stop) {
        (void)stop;
        CGFloat y=24+i*26;
        BOOL ours=[row[@"build"] isEqual:@"404"];
        NSRect band=NSMakeRect(0,y+1,W,24);
        if (ours) {
            NSBezierPath *p=[NSBezierPath bezierPathWithRoundedRect:band xRadius:7 yRadius:7];
            [ink(0xff8a6e,.17) setFill]; [p fill]; [ink(0xff8a6e,.45) setStroke]; [p stroke];
        } else if (i%2==0) { [ink(0xffffff,.03) setFill]; [[NSBezierPath bezierPathWithRoundedRect:band xRadius:7 yRadius:7] fill]; }
        NSDictionary *a=attrs(12,ours?NSFontWeightBold:NSFontWeightRegular,ink(0xfffaf5,ours?1:.86),0);
        NSDictionary *dim=attrs(12,NSFontWeightRegular,ink(0xffffff,.5),0);
        CGFloat ty=y+5;
        [[NSString stringWithFormat:@"%lu",(unsigned long)i+1] drawAtPoint:NSMakePoint(8,ty) withAttributes:dim];
        NSString *name=[row[@"build"] stringByReplacingOccurrencesOfString:@"-rs50" withString:@" rs50"];
        [name drawAtPoint:NSMakePoint(34,ty) withAttributes:a];
        if (ours) [@"IN USE" drawAtPoint:NSMakePoint(66,ty+2) withAttributes:attrs(9,NSFontWeightHeavy,ink(0xffb08a,1),.6)];
        right([row[@"drives"] description],dim,168,ty);
        right([NSString stringWithFormat:@"%.2f",[row[@"fps"] doubleValue]],a,218,ty);
        right([NSString stringWithFormat:@"%@ ms",row[@"worst"]],a,280,ty);
        id g=row[@"gaps"];
        right(g==NSNull.null||!g ? @"—" : [NSString stringWithFormat:@"%.0f",[g doubleValue]],a,W-8,ty);
    }];
}
@end

@interface SessionsList : NSView
@property(strong) NSArray<Session *> *sessions;
@property NSInteger hover;
@property(strong) NSTrackingArea *area;
@end
@implementation SessionsList
- (BOOL)isFlipped { return YES; }
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.area) [self removeTrackingArea:self.area];
    self.area=[[NSTrackingArea alloc] initWithRect:NSZeroRect options:NSTrackingMouseMoved|NSTrackingMouseEnteredAndExited|NSTrackingActiveInKeyWindow|NSTrackingInVisibleRect owner:self userInfo:nil];
    [self addTrackingArea:self.area];
}
- (NSInteger)rowAt:(NSEvent *)e { NSPoint p=[self convertPoint:e.locationInWindow fromView:nil]; NSInteger i=(NSInteger)(p.y/46); return i>=0 && i<(NSInteger)self.sessions.count ? i : -1; }
- (void)mouseMoved:(NSEvent *)e { self.hover=[self rowAt:e]; [self setNeedsDisplay:YES]; }
- (void)mouseExited:(NSEvent *)e { (void)e; self.hover=-1; [self setNeedsDisplay:YES]; }
- (void)mouseDown:(NSEvent *)e {
    NSInteger i=[self rowAt:e];
    if (i>=0) [NSWorkspace.sharedWorkspace activateFileViewerSelectingURLs:@[[NSURL fileURLWithPath:self.sessions[i].path]]];
}
- (void)resetCursorRects { [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor]; }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSDateFormatter *df=[NSDateFormatter new];
    df.dateFormat=[NSDateFormatter dateFormatFromTemplate:@"EEE MMM d jj:mm" options:0 locale:NSLocale.currentLocale];
    CGFloat W=NSWidth(self.bounds);
    [self.sessions enumerateObjectsUsingBlock:^(Session *s, NSUInteger i, BOOL *stop) {
        (void)stop;
        CGFloat y=i*46;
        if ((NSInteger)i==self.hover) { [ink(0xffffff,.07) setFill]; [[NSBezierPath bezierPathWithRoundedRect:NSMakeRect(0,y+2,W,42) xRadius:9 yRadius:9] fill]; }
        else if (i%2==0) { [ink(0xffffff,.03) setFill]; [[NSBezierPath bezierPathWithRoundedRect:NSMakeRect(0,y+2,W,42) xRadius:9 yRadius:9] fill]; }
        [[df stringFromDate:s.start] drawAtPoint:NSMakePoint(12,y+7) withAttributes:attrs(12.5,NSFontWeightSemibold,ink(0xfffaf5,.95),0)];
        NSString *sub=[NSString stringWithFormat:@"%@%@",sessionLine(s),[s.version hasPrefix:@"m404"]?@"":(s.version.length?[@" · " stringByAppendingString:[s.version componentsSeparatedByString:@"-"].firstObject]:@"")];
        [sub drawAtPoint:NSMakePoint(12,y+24) withAttributes:attrs(11,NSFontWeightRegular,ink(0xffffff,.58),0)];
        NSString *icon=s.status==0?@"checkmark.circle.fill":s.status<0?@"circle.dashed":@"exclamationmark.triangle.fill";
        unsigned col=s.status==0?0x9ff0c0:s.status<0?0xbdb8cd:0xffc27a;
        NSImage *m=symbol(icon,13,ink(col,1));
        [m drawInRect:NSMakeRect(W-12-m.size.width,y+23-m.size.height/2,m.size.width,m.size.height) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:1 respectFlipped:YES hints:nil];
    }];
}
@end

#pragma mark - Home

@interface KeyArt : NSView
@property(strong) NSImage *scene, *screenSymbol;
@property(copy) NSArray<NSString *> *chips;
@end
@implementation KeyArt
- (BOOL)isOpaque { return YES; }
- (BOOL)mouseDownCanMoveWindow { return YES; }
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    [ink(0x101019,1) setFill]; NSRectFill(self.bounds);
    NSGraphicsContext.currentContext.imageInterpolation=NSImageInterpolationHigh;
    NSRect hero=NSMakeRect(0,barHeight,sceneWidth,sceneHeight-barHeight);
    if (!self.scene.isValid) {
        NSGradient *sky=[[NSGradient alloc] initWithColors:@[
            ink(0x201435,1),ink(0x633e79,1),ink(0xf28c72,1)]];
        [sky drawInRect:hero angle:-32];
    }
    [self.scene drawInRect:hero fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:1 respectFlipped:YES hints:nil];
    [NSGraphicsContext saveGraphicsState];
    NSRectClip(hero);
    NSGradient *shade=[[NSGradient alloc] initWithStartingColor:ink(0x0b071c,.62) endingColor:ink(0x0b071c,0)];
    [shade drawFromPoint:NSMakePoint(60,239) toPoint:NSMakePoint(470,239) options:NSGradientDrawsBeforeStartingLocation];
    NSGradient *floor=[[NSGradient alloc] initWithStartingColor:ink(0x0b071c,.55) endingColor:ink(0x0b071c,0)];
    [floor drawFromPoint:NSMakePoint(0,barHeight) toPoint:NSMakePoint(0,barHeight+120) options:0];
    [NSGraphicsContext restoreGraphicsState];
    drawVI(NSMakeRect(63,269,204,150),YES);
    centered(@"VICTORY METAL",attrs(17,NSFontWeightHeavy,ink(0xfff8f7,1),3.05),166.5,239);
    [ink(0xffe9d8,.16) setFill]; NSRectFillUsingOperation(NSMakeRect(0,barHeight-1,sceneWidth,1),NSCompositingOperationSourceOver);
    CGFloat x=26;
    [self.screenSymbol drawAtPoint:NSMakePoint(x,round(28-self.screenSymbol.size.height*.5)) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:1];
    x+=self.screenSymbol.size.width+9;
    NSDictionary *a=attrs(13,NSFontWeightMedium,ink(0xece8f2,.93),.03);
    for (NSUInteger i=0;i<self.chips.count;i++) {
        NSString *s=self.chips[i];
        [s drawAtPoint:NSMakePoint(x,20) withAttributes:a];
        x+=ceil([s sizeWithAttributes:a].width);
        if (i+1<self.chips.count) { [ink(0xded5ee,.48) setFill]; [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(x+10,26.5,3,3)] fill]; x+=23; }
    }
    // The build name left of this divider is the BuildButton picker.
    [ink(0xe7deff,.19) setFill]; NSRectFillUsingOperation(NSMakeRect(740,20,1,16),NSCompositingOperationSourceOver);
}
@end

@interface HomeWindow : NSWindow @end

#pragma mark - App

@interface Player : NSObject <NSApplicationDelegate,NSWindowDelegate,NSMenuItemValidation>
@property(strong) HomeWindow *panel;
@property(strong) KeyArt *art;
@property(strong) ActionButton *playButton, *options, *gear;
@property(strong) ModeSwitch *modeSwitch;
@property(strong) PillButton *testedPill;
@property(strong) BuildButton *buildButton;
@property(strong) NSTextField *subtitle, *status;
@property(strong) NSProgressIndicator *loader;
@property(strong) Drawer *drawer;
@property(strong) NSSegmentedControl *tabs;
@property(strong) NSScrollView *scroll;
@property(strong) FormView *form;
@property(strong) NSButton *resetButton;
@property(strong) Toast *toast;
@property NSInteger tab;
@property(strong) NSTask *player;
@property(strong) NSTimer *timer;
@property(copy) NSString *logPath, *lastMessage, *phase;
@property(strong) NSDate *started;
@property(strong) NSDictionary *builds;
@property(strong) NSArray<Session *> *sessions;
@property BOOL loaded, starting, sessionsLoading, snapshotMode, busy, zverRunning;
@property(strong) NSTimer *busyTimer;
@end

@interface Player ()
- (void)closeDrawer;
@end

@implementation HomeWindow
- (void)cancelOperation:(id)sender { (void)sender; [(Player *)NSApp.delegate closeDrawer]; }
- (BOOL)canBecomeKeyWindow { return YES; }
// Left and right change the mode from the home screen when nothing else has focus.
- (void)keyDown:(NSEvent *)e {
    Player *p=(Player *)NSApp.delegate;
    unichar c=e.charactersIgnoringModifiers.length ? [e.charactersIgnoringModifiers characterAtIndex:0] : 0;
    BOOL plain=!(e.modifierFlags & (NSEventModifierFlagCommand|NSEventModifierFlagOption|NSEventModifierFlagControl));
    if (plain && !p.drawer && p.modeSwitch.enabled && (c==NSLeftArrowFunctionKey || c==NSRightArrowFunctionKey)) {
        [p.modeSwitch step:c==NSLeftArrowFunctionKey?-1:1];
        return;
    }
    [super keyDown:e];
}
@end

@implementation Player

#pragma mark Menus and tools

- (NSMenuItem *)item:(NSMenu *)m title:(NSString *)t action:(SEL)a key:(NSString *)k {
    NSMenuItem *i=[m addItemWithTitle:t action:a keyEquivalent:k];
    if (a && [self respondsToSelector:a]) i.target=self;
    return i;
}
- (void)addBuildsToMenu:(NSMenu *)menu {
    NSArray<NSString *> *titles=buildTitles();
    for (NSInteger tag=0; tag<(NSInteger)titles.count; tag++)
        if (validBuild(tag)) [self item:menu title:titles[tag] action:@selector(pickBuild:) key:@""].tag=tag;
}
- (void)installMenu {
    NSMenu *bar=[NSMenu new];
    NSMenu *app=[[NSMenu alloc] initWithTitle:@"VIctory Metal"];
    [bar addItemWithTitle:@"VIctory Metal" action:NULL keyEquivalent:@""].submenu=app;
    [self item:app title:@"About VIctory Metal" action:@selector(showInfo:) key:@""];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Settings…" action:@selector(toggleSettings:) key:@","];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Hide VIctory Metal" action:@selector(hide:) key:@"h"];
    NSMenuItem *others=[self item:app title:@"Hide Others" action:@selector(hideOtherApplications:) key:@"h"];
    others.keyEquivalentModifierMask=NSEventModifierFlagCommand|NSEventModifierFlagOption;
    [self item:app title:@"Show All" action:@selector(unhideAllApplications:) key:@""];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Quit VIctory Metal" action:@selector(terminate:) key:@"q"];
    NSMenu *game=[[NSMenu alloc] initWithTitle:@"Game"];
    [bar addItemWithTitle:@"Game" action:NULL keyEquivalent:@""].submenu=game;
    [self item:game title:@"Play" action:@selector(play:) key:@"p"];
    [game addItem:NSMenuItem.separatorItem];
    [self addBuildsToMenu:game];
    [game addItem:NSMenuItem.separatorItem];
    for (NSInteger m=0;m<3;m++) {
        NSMenuItem *i=[self item:game title:[NSString stringWithFormat:@"%@ Mode",modeName(m)] action:@selector(pickMode:) key:[NSString stringWithFormat:@"%ld",(long)m+1]];
        i.tag=m;
    }
    [game addItem:NSMenuItem.separatorItem];
    [self item:game title:@"Verify Game Files" action:@selector(verify:) key:@""];
    [self item:game title:@"Show Effective Settings" action:@selector(showEffectiveSettings:) key:@""];
    [self item:game title:@"Restore Tested Settings" action:@selector(restoreTested:) key:@""];
    [game addItem:NSMenuItem.separatorItem];
    [self item:game title:@"Open Latest Log" action:@selector(openLatestLog:) key:@"l"];
    NSMenuItem *logs=[self item:game title:@"Show Session Logs" action:@selector(showLogs:) key:@"l"];
    logs.keyEquivalentModifierMask=NSEventModifierFlagCommand|NSEventModifierFlagShift;
    [self item:game title:@"Copy Diagnostics" action:@selector(copyDiagnostics:) key:@""];
    NSMenu *edit=[[NSMenu alloc] initWithTitle:@"Edit"];
    [bar addItemWithTitle:@"Edit" action:NULL keyEquivalent:@""].submenu=edit;
    [edit addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
    [edit addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
    NSMenu *win=[[NSMenu alloc] initWithTitle:@"Window"];
    [bar addItemWithTitle:@"Window" action:NULL keyEquivalent:@""].submenu=win;
    [win addItemWithTitle:@"Minimize" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
    [win addItemWithTitle:@"Close" action:@selector(performClose:) keyEquivalent:@"w"];
    NSApp.mainMenu=bar; NSApp.windowsMenu=win;
}
// While a session starts the choices are locked: they would not reach the
// game that is already loading.
- (BOOL)validateMenuItem:(NSMenuItem *)item {
    if (item.action==@selector(play:)) return !self.starting && !self.player;
    if (item.action==@selector(pickBuild:)) { item.state=item.tag==buildIndex(); return !self.starting && !self.player; }
    // The modes are build 404's; Zver has its own fixed profile.
    if (item.action==@selector(pickMode:)) { item.state=item.tag==currentMode(); return !self.starting && !zverPicked(); }
    if (item.action==@selector(toggleSettings:)) return self.panel!=nil && !self.starting;
    if (item.action==@selector(restoreTested:)) return self.panel!=nil && !self.starting && !isTested();
    return YES;
}
- (void)more:(ActionButton *)button {
    NSMenu *m=[NSMenu new];
    [self item:m title:@"Settings…" action:@selector(toggleSettings:) key:@","];
    [self item:m title:@"Verify Game Files" action:@selector(verify:) key:@""];
    [self item:m title:@"Show Effective Settings" action:@selector(showEffectiveSettings:) key:@""];
    [m addItem:NSMenuItem.separatorItem];
    [self item:m title:@"Open Latest Log" action:@selector(openLatestLog:) key:@"l"];
    [self item:m title:@"Show Session Logs" action:@selector(showLogs:) key:@""];
    [self item:m title:@"Copy Diagnostics" action:@selector(copyDiagnostics:) key:@""];
    [m addItem:NSMenuItem.separatorItem];
    [self item:m title:@"About VIctory Metal" action:@selector(showInfo:) key:@""];
    [m addItemWithTitle:@"Quit VIctory Metal" action:@selector(terminate:) keyEquivalent:@"q"].target=NSApp;
    [m popUpMenuPositioningItem:nil atLocation:NSMakePoint(-190,-4) inView:button];
    button.hovered=NO; [button setNeedsDisplay:YES];
}
// The build picker's menu opens with the current build over the picker,
// like a pop-up button. The button is flipped: its top left is (0,0).
- (void)buildMenu:(BuildButton *)button {
    NSMenu *m=[NSMenu new];
    [self addBuildsToMenu:m];
    [m popUpMenuPositioningItem:[m itemWithTag:buildIndex()] atLocation:NSMakePoint(-14,0) inView:button];
    button.hovered=NO; [button setNeedsDisplay:YES];
}
- (void)pickBuild:(NSMenuItem *)item {
    if (self.starting || self.player) return;
    if (!validBuild(item.tag) || item.tag==buildIndex()) return;
    [prefs() setInteger:item.tag forKey:@"build"];
    self.sessions=nil;
    [self refreshState];
    [self refreshSubtitle];
    if (self.drawer) [self buildTab:self.tab keepScroll:YES];
    [self toast:buildName()];
}
- (void)showLogs:(id)sender {
    (void)sender;
    NSString *directory=logDir();
    if (![NSWorkspace.sharedWorkspace openURL:[NSURL fileURLWithPath:directory isDirectory:YES]]) NSBeep();
}
- (void)openLatestLog:(id)sender {
    (void)sender;
    NSString *p=logPaths(1).firstObject;
    if (!p) { [self toast:@"No session logs yet"]; return; }
    NSURL *u=[NSURL fileURLWithPath:p];
    if (![NSWorkspace.sharedWorkspace openURL:u]) [NSWorkspace.sharedWorkspace activateFileViewerSelectingURLs:@[u]];
}
- (void)showInfo:(id)sender {
    (void)sender;
    if (r7Picked()) {
        [NSApp orderFrontStandardAboutPanelWithOptions:@{NSAboutPanelOptionApplicationName:@"VIctory-SebMac", NSAboutPanelOptionApplicationVersion:@"1.0.0", NSAboutPanelOptionVersion:@"R7 · Release candidate"}];
        return;
    }
    NSString *credits=[NSString stringWithFormat:@"Build 404 · 378 engine (49001f3c), present-wait fix, native f16 compute\nRuntime %@\n%@ · %@ · %@\nLauncher %@",runtimeVersion(),modeResolution(currentMode()),upscalerName(),
        [prefs() boolForKey:@"frameGen"]?@"2× frame generation":@"native frames",launcherVersion];
    [NSApp orderFrontStandardAboutPanelWithOptions:@{NSAboutPanelOptionApplicationName:@"VIctory Metal",NSAboutPanelOptionApplicationVersion:@"Build 404",
        NSAboutPanelOptionVersion:@"",NSAboutPanelOptionCredits:[[NSAttributedString alloc] initWithString:credits attributes:@{NSFontAttributeName:[NSFont systemFontOfSize:11],NSForegroundColorAttributeName:NSColor.secondaryLabelColor}]}];
}
- (void)showText:(NSString *)text title:(NSString *)title info:(NSString *)info {
    NSAlert *a=[NSAlert new];
    a.messageText=title; a.informativeText=info ?: @"";
    NSScrollView *sv=[[NSScrollView alloc] initWithFrame:NSMakeRect(0,0,480,230)];
    sv.hasVerticalScroller=YES; sv.borderType=NSBezelBorder;
    NSTextView *tv=[[NSTextView alloc] initWithFrame:sv.bounds];
    tv.editable=NO; tv.font=[NSFont monospacedSystemFontOfSize:11 weight:NSFontWeightRegular]; tv.string=text;
    tv.autoresizingMask=NSViewWidthSizable; tv.textContainerInset=NSMakeSize(6,6);
    sv.documentView=tv; a.accessoryView=sv;
    [a addButtonWithTitle:@"Close"]; [a addButtonWithTitle:@"Copy"];
    void (^done)(NSModalResponse)=^(NSModalResponse r) {
        if (r==NSAlertSecondButtonReturn) { [NSPasteboard.generalPasteboard clearContents]; [NSPasteboard.generalPasteboard setString:text forType:NSPasteboardTypeString]; [self toast:@"Copied"]; }
    };
    if (self.panel.isVisible) [a beginSheetModalForWindow:self.panel completionHandler:done]; else done([a runModal]);
}
- (void)inspectR7:(BOOL)verify {
    [self toast:verify?@"Checking R7…":@"Reading R7 settings…"];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
        int rc=0;
        NSString *out=readProcess(NSBundle.mainBundle.executablePath,@[@"--dry-run",@"R7"],&rc);
        BOOL ok=rc==0 && [out containsString:@"verified SHA-256"] && [out containsString:@"VICTORY_OUTPUT=1920x1080"];
        dispatch_async(dispatch_get_main_queue(), ^{
            [self showText:out title:ok?(verify?@"R7 runtime verified":@"R7 launch settings"):@"R7 check failed"
                      info:ok?@"VIctory-SebMac 1.0.0 · R7. The runtime manifest and launch settings were checked without starting the game.":@"Review the details below."];
        });
    });
}
- (void)verify:(id)sender {
    if (r7Picked()) { [self inspectR7:YES]; return; }
    (void)sender;
    [self toast:@"Verifying game files…"];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
        int rc=0;
        NSString *out=readProcess(@"/bin/sh",@[script(),@"--check"],&rc);
        dispatch_async(dispatch_get_main_queue(), ^{
            [self showText:out title:rc==0?@"Game files verified":@"Verification failed"
                      info:rc==0?@"Runtime checksums, the Wine loader, the Metal bridge and the local game files all passed.":@"Something changed or is missing. The details are below."];
        });
    });
}
- (void)showEffectiveSettings:(id)sender {
    if (r7Picked()) { [self inspectR7:NO]; return; }
    (void)sender;
    int rc=0;
    NSString *out=readProcess(@"/bin/sh",[@[script(),@"--print-settings"] arrayByAddingObjectsFromArray:overrides()],&rc);
    NSArray *o=overrides();
    NSString *info=o.count ? [NSString stringWithFormat:@"The tested 404 profile plus %lu change%@ from this launcher, listed last:\n%@",(unsigned long)o.count,o.count==1?@"":@"s",[o componentsJoinedByString:@"\n"]]
                           : @"Exactly the tested 404 profile.";
    [self showText:out title:@"Settings for the next session" info:info];
}
- (NSString *)diagnostics {
    char model[64]={0}; size_t n=sizeof model;
    sysctlbyname("hw.model",model,&n,NULL,0);
    NSMutableString *s=[NSMutableString new];
    if (r7Picked()) {
        [s appendFormat:@"VIctory-SebMac 1.0.0 · R7 candidate · 1080p MetalFX · 2× frame generation\n%@ · %s\n",NSProcessInfo.processInfo.operatingSystemVersionString,model];
    } else {
    [s appendFormat:@"VIctory Metal launcher %@ · build 404 · runtime %@\n",launcherVersion,runtimeVersion()];
    [s appendFormat:@"%@ · %s\n",NSProcessInfo.processInfo.operatingSystemVersionString,model];
    [s appendFormat:@"Play starts %@\n",buildName()];
    [s appendFormat:@"Mode %@ (%@) · %@\n",modeName(currentMode()),modeResolution(currentMode()),isTested()?@"tested settings":@"custom settings"];
    for (NSString *o in overrides()) [s appendFormat:@"  %@\n",o];
    }
    NSString *log=logPaths(1).firstObject;
    if (log) {
        [s appendFormat:@"Latest log %@\n",log];
        NSArray *lines=[tailOf(log,16384) componentsSeparatedByString:@"\n"];
        NSRange r=NSMakeRange(lines.count>40?lines.count-40:0,MIN(40,lines.count));
        [s appendString:[[lines subarrayWithRange:r] componentsJoinedByString:@"\n"]];
    }
    return s;
}
- (void)copyDiagnostics:(id)sender {
    (void)sender;
    [NSPasteboard.generalPasteboard clearContents];
    [NSPasteboard.generalPasteboard setString:[self diagnostics] forType:NSPasteboardTypeString];
    [self toast:@"Diagnostics copied"];
}
- (void)toast:(NSString *)text {
    if (!self.panel.isVisible) return;
    if (!self.toast) { self.toast=[Toast new]; }
    self.toast.text=text;
    CGFloat w=ceil([text sizeWithAttributes:attrs(12.5,NSFontWeightSemibold,NSColor.whiteColor,0)].width)+36;
    CGFloat open=self.drawer?drawerWidth:0; // keep it over the art, clear of the drawer
    self.toast.frame=NSMakeRect(round((sceneWidth-open-w)/2),sceneHeight-62,w,30);
    [self.toast setNeedsDisplay:YES];
    [self.art addSubview:self.toast positioned:NSWindowAbove relativeTo:nil];
    self.toast.alphaValue=1;
    NSString *shown=text;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,(int64_t)(1.8*NSEC_PER_SEC)),dispatch_get_main_queue(),^{
        if (![self.toast.text isEqual:shown]) return;
        [NSAnimationContext runAnimationGroup:^(NSAnimationContext *c){ c.duration=.35; self.toast.animator.alphaValue=0; }
                            completionHandler:^{ if ([self.toast.text isEqual:shown]) [self.toast removeFromSuperview]; }];
    });
}

#pragma mark Home window

- (void)showHome {
    if (self.panel) { [self.panel makeKeyAndOrderFront:nil]; return; }
    self.panel=[[HomeWindow alloc] initWithContentRect:NSMakeRect(0,0,sceneWidth,sceneHeight)
        styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskFullSizeContentView|NSWindowStyleMaskClosable|NSWindowStyleMaskMiniaturizable
        backing:NSBackingStoreBuffered defer:NO];
    self.panel.title=@"VIctory Metal";
    self.panel.titleVisibility=NSWindowTitleHidden;
    self.panel.titlebarAppearsTransparent=YES;
    self.panel.titlebarSeparatorStyle=NSTitlebarSeparatorStyleNone;
    self.panel.appearance=[NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    self.panel.backgroundColor=ink(0x101019,1);
    self.panel.releasedWhenClosed=NO;
    self.panel.movableByWindowBackground=YES;
    self.panel.delegate=self;
    self.panel.frameAutosaveName=@"VIctoryMetalHome";
    KeyArt *v=[[KeyArt alloc] initWithFrame:NSMakeRect(0,0,sceneWidth,sceneHeight)];
    self.art=v; self.panel.contentView=v;
    NSString *artPath=[NSBundle.mainBundle pathForResource:@"Causeway" ofType:@"png"];
    if (artPath) v.scene=[[NSImage alloc] initWithContentsOfFile:artPath];
    v.screenSymbol=symbol(@"display",14,ink(0xccc8df,1));


    self.playButton=[[ActionButton alloc] initWithFrame:NSMakeRect(63,148,204,52)];
    self.playButton.title=@"Play";
    self.playButton.target=self; self.playButton.action=@selector(play:);
    self.playButton.keyEquivalent=@"\r";
    self.playButton.toolTip=@"Start the game (Return)";
    [v addSubview:self.playButton];

    self.modeSwitch=[[ModeSwitch alloc] initWithFrame:NSMakeRect(51,104,228,30)];
    self.modeSwitch.target=self; self.modeSwitch.action=@selector(modeSwitched:);
    [v addSubview:self.modeSwitch];

    self.subtitle=label(@"",11.5,NSFontWeightMedium,ink(0xfff3ea,.72));
    self.subtitle.frame=NSMakeRect(30,74,270,18);
    self.subtitle.alignment=NSTextAlignmentCenter;
    self.subtitle.lineBreakMode=NSLineBreakByTruncatingTail;
    [v addSubview:self.subtitle];

    self.status=label(@"",14,NSFontWeightSemibold,ink(0xfff7e9,1));
    self.status.frame=NSMakeRect(40,141,250,22);
    self.status.alignment=NSTextAlignmentCenter;
    self.status.hidden=YES;
    [v addSubview:self.status];
    self.loader=[[NSProgressIndicator alloc] initWithFrame:NSMakeRect(154,172,22,22)];
    self.loader.style=NSProgressIndicatorStyleSpinning;
    self.loader.indeterminate=YES; self.loader.displayedWhenStopped=NO;
    [v addSubview:self.loader];

    self.options=[[ActionButton alloc] initWithFrame:NSMakeRect(sceneWidth-49,11,34,34)];
    self.options.compact=YES; self.options.title=@"More";
    self.options.toolTip=@"More options"; self.options.accessibilityLabel=@"More options";
    self.options.target=self; self.options.action=@selector(more:);
    [v addSubview:self.options];
    self.gear=[[ActionButton alloc] initWithFrame:NSMakeRect(sceneWidth-87,11,34,34)];
    self.gear.compact=YES; self.gear.title=@"Settings";
    self.gear.icon=symbol(@"gearshape.fill",15,ink(0xfffcff,1));
    self.gear.toolTip=@"Settings (⌘,)"; self.gear.accessibilityLabel=@"Settings";
    self.gear.target=self; self.gear.action=@selector(toggleSettings:);
    [v addSubview:self.gear];
    self.testedPill=[PillButton new];
    self.testedPill.target=self; self.testedPill.action=@selector(pillClicked:);
    [v addSubview:self.testedPill];
    self.buildButton=[BuildButton new];
    self.buildButton.target=self; self.buildButton.action=@selector(buildMenu:);
    self.buildButton.toolTip=@"Choose the build Play starts";
    [v addSubview:self.buildButton];

    self.panel.autorecalculatesKeyViewLoop=YES;
    [self refreshState];
    self.busy=!self.snapshotMode && bottleBusy(NO);
    [self refreshSubtitle];
    if (!self.snapshotMode) {
        self.busyTimer=[NSTimer timerWithTimeInterval:3 target:self selector:@selector(watchBottle:) userInfo:nil repeats:YES];
        self.busyTimer.tolerance=1;
        [NSRunLoop.mainRunLoop addTimer:self.busyTimer forMode:NSRunLoopCommonModes];
    }
    if (![self.panel setFrameUsingName:@"VIctoryMetalHome"]) [self.panel center];
    [self.panel makeKeyAndOrderFront:nil];
    if (!self.snapshotMode) [NSApp activate];
}
// Another game or a test holding the bottle shows on the home screen, so Play
// does not look broken. The subtitle comes back when that session closes.
- (void)watchBottle:(NSTimer *)t {
    (void)t;
    if (self.starting || !self.panel) return;
    BOOL busy=bottleBusy(NO);
    if (busy==self.busy) return;
    self.busy=busy;
    [self refreshSubtitle];
}
- (void)refreshState {
    BOOL tested=isTested();
    self.art.chips=chips();
    [self.art setNeedsDisplay:YES];
    BOOL zver=zverPicked();
    self.modeSwitch.selected=currentMode(); [self.modeSwitch setNeedsDisplay:YES];
    // Zver has one fixed profile: the modes stay visible but are build 404's.
    if (!self.starting) {
        self.modeSwitch.enabled=!zver; [self.modeSwitch setNeedsDisplay:YES];
        self.modeSwitch.alphaValue=zver?.45:1;
        self.modeSwitch.toolTip=zver?@"The modes are build 404's. Zver has its own fixed profile.":@"Graphics mode (⌘1, ⌘2, ⌘3)";
        self.buildButton.enabled=!self.player;
    }
    // The picker's right edge sits at the bar's divider (x 740); the
    // tested/custom pill is build 404's, so Zver hides it.
    CGFloat bw=self.buildButton.preferredWidth;
    self.buildButton.frame=NSMakeRect(736-bw,14,bw,28);
    [self.buildButton setNeedsDisplay:YES];
    self.testedPill.hidden=zver;
    self.testedPill.tested=tested;
    CGFloat w=self.testedPill.preferredWidth;
    self.testedPill.frame=NSMakeRect(round(736-bw+8-14-w),15,w,26);
    self.testedPill.toolTip=tested?@"The game will run the tested 404 profile":@"You changed settings from the tested 404 profile. Click to review.";
    self.testedPill.accessibilityLabel=tested?@"Tested settings":@"Custom settings";
    [self.testedPill setNeedsDisplay:YES];
    self.resetButton.enabled=!tested && !zver;
}
- (void)refreshSubtitle {
    if (self.starting) return;
    if (self.zverRunning) {
        self.subtitle.stringValue=[buildName() stringByAppendingString:@" is running"];
        self.subtitle.toolTip=r7Picked()?logDir():@"Log files are in the selected legacy runtime’s runs directory.";
        return;
    }
    if (self.busy) {
        self.subtitle.stringValue=@"Another VIctory session is running";
        self.subtitle.toolTip=@"A game or test is using the VIctory bottle. You can play once it closes.";
        return;
    }
    // The session history is build 404's; Zver logs to its own checkout.
    if (zverPicked()) {
        self.subtitle.stringValue=r7Picked()?@"VIctory-SebMac · 1080p · separate R7 saves":r1Picked()?[buildName() stringByAppendingString:@" · Zver saves"]:@"Zver · experimental · its own saves";
        self.subtitle.toolTip=zverText();
        return;
    }
    self.subtitle.stringValue=@"Press Return to play"; self.subtitle.toolTip=nil;
    NSString *latest=logPaths(1).firstObject;
    if (!latest) return;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^{
        Session *s=parseSession(latest);
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!s || self.starting || self.busy || self.zverRunning || zverPicked()) return;
            NSDateFormatter *df=[NSDateFormatter new];
            df.doesRelativeDateFormatting=YES; df.dateStyle=NSDateFormatterShortStyle; df.timeStyle=NSDateFormatterShortStyle;
            self.subtitle.stringValue=[NSString stringWithFormat:@"Last played %@ · %@",[df stringFromDate:s.start],durationText(s.duration)];
            self.subtitle.toolTip=sessionLine(s);
        });
    });
}
- (void)modeSwitched:(ModeSwitch *)sender { [self setMode:sender.selected]; }
- (void)pickMode:(NSMenuItem *)item { [self setMode:item.tag]; }
- (void)setMode:(NSInteger)m {
    if (self.starting || zverPicked()) return;
    [prefs() setInteger:m forKey:@"mode"];
    [self refreshState];
    if (self.drawer && self.tab==0) [self buildTab:0 keepScroll:YES];
    [self toast:[NSString stringWithFormat:@"%@ mode · %@",modeName(m),modeResolution(m)]];
}
- (void)pillClicked:(id)sender { (void)sender; [self openDrawerTab:0]; }
- (void)restoreTested:(id)sender {
    (void)sender;
    for (NSString *k in testedDefaults()) [prefs() removeObjectForKey:k];
    [self refreshState];
    if (self.drawer) [self buildTab:self.tab keepScroll:YES];
    [self toast:@"Tested 404 settings restored"];
}

#pragma mark Settings drawer

- (void)toggleSettings:(id)sender {
    (void)sender;
    if (self.drawer) [self closeDrawer]; else [self openDrawerTab:self.tab];
}
- (void)openDrawerTab:(NSInteger)tab {
    if (!self.panel || self.starting) return;
    self.tab=tab; // setMode and Restore rebuild the tab that is showing
    if (self.drawer) { self.tabs.selectedSegment=tab; [self buildTab:tab keepScroll:NO]; return; }
    CGFloat h=sceneHeight-barHeight;
    Drawer *d=[[Drawer alloc] initWithFrame:NSMakeRect(sceneWidth,barHeight,drawerWidth,h)];
    self.drawer=d;
    NSTextField *title=label(@"Settings",20,NSFontWeightBold,ink(0xfffaf5,1));
    title.frame=NSMakeRect(22,h-48,200,28);
    [d addSubview:title];
    ActionButton *close=[[ActionButton alloc] initWithFrame:NSMakeRect(drawerWidth-50,h-47,28,28)];
    close.compact=YES; close.icon=symbol(@"xmark",12,ink(0xfffcff,1));
    close.toolTip=@"Close (Esc)"; close.accessibilityLabel=@"Close settings";
    close.target=self; close.action=@selector(toggleSettings:);
    [d addSubview:close];
    self.tabs=[NSSegmentedControl segmentedControlWithLabels:@[@"Graphics",@"Controls",@"Launcher",@"Builds",@"Sessions"]
        trackingMode:NSSegmentSwitchTrackingSelectOne target:self action:@selector(tabChanged:)];
    self.tabs.frame=NSMakeRect(20,h-86,drawerWidth-40,26);
    self.tabs.segmentDistribution=NSSegmentDistributionFillEqually;
    self.tabs.selectedSegment=tab;
    [d addSubview:self.tabs];
    self.scroll=[[NSScrollView alloc] initWithFrame:NSMakeRect(1,58,drawerWidth-1,h-58-96)];
    self.scroll.drawsBackground=NO; self.scroll.hasVerticalScroller=YES; self.scroll.autohidesScrollers=YES;
    self.scroll.scrollerStyle=NSScrollerStyleOverlay;
    self.form=[[FormView alloc] initWithFrame:NSMakeRect(0,0,drawerWidth-1,10)];
    self.scroll.documentView=self.form;
    [d addSubview:self.scroll];
    self.resetButton=[NSButton buttonWithTitle:@"Restore Tested Settings" target:self action:@selector(restoreTested:)];
    self.resetButton.frame=NSMakeRect(16,14,200,30);
    [d addSubview:self.resetButton];
    NSButton *done=[NSButton buttonWithTitle:@"Done" target:self action:@selector(toggleSettings:)];
    done.frame=NSMakeRect(drawerWidth-96,14,80,30);
    [d addSubview:done];
    [self.art addSubview:d positioned:NSWindowBelow relativeTo:self.toast.superview?self.toast:nil];
    [self buildTab:tab keepScroll:NO];
    [self refreshState];
    d.alphaValue=self.snapshotMode?1:0;
    NSRect to=NSMakeRect(sceneWidth-drawerWidth,barHeight,drawerWidth,h);
    if (self.snapshotMode) { d.frame=to; return; }
    [NSAnimationContext runAnimationGroup:^(NSAnimationContext *c){
        c.duration=.22; c.timingFunction=[CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
        d.animator.frame=to; d.animator.alphaValue=1;
    } completionHandler:nil];
}
- (void)closeDrawer {
    Drawer *d=self.drawer;
    if (!d) return;
    self.drawer=nil; self.tabs=nil; self.scroll=nil; self.form=nil; self.resetButton=nil;
    [NSAnimationContext runAnimationGroup:^(NSAnimationContext *c){
        c.duration=.18; c.timingFunction=[CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseIn];
        d.animator.frame=NSOffsetRect(d.frame,drawerWidth,0); d.animator.alphaValue=0;
    } completionHandler:^{ [d removeFromSuperview]; }];
}
- (void)tabChanged:(NSSegmentedControl *)sender { self.tab=sender.selectedSegment; [self buildTab:self.tab keepScroll:NO]; }

// Form building. The form is flipped; y grows downward.
static const CGFloat formX=22, formW=348;
static void disableAll(NSView *v) {
    if ([v isKindOfClass:NSControl.class]) ((NSControl *)v).enabled=NO;
    for (NSView *s in v.subviews) disableAll(s);
}
- (void)section:(NSString *)title y:(CGFloat *)y {
    *y+=*y>14?16:2;
    NSTextField *t=label(title.uppercaseString,10.5,NSFontWeightBold,ink(0xffffff,.46));
    t.attributedStringValue=[[NSAttributedString alloc] initWithString:title.uppercaseString attributes:attrs(10.5,NSFontWeightBold,ink(0xffffff,.46),.8)];
    t.frame=NSMakeRect(formX,*y,formW,16);
    [self.form addSubview:t];
    *y+=24;
}
- (void)paragraph:(NSString *)text size:(CGFloat)size alpha:(CGFloat)alpha y:(CGFloat *)y {
    NSFont *f=[NSFont systemFontOfSize:size];
    NSTextField *t=[NSTextField wrappingLabelWithString:text];
    t.font=f; t.textColor=ink(0xfff8f2,alpha); t.selectable=NO;
    CGFloat h=ceil([t.cell cellSizeForBounds:NSMakeRect(0,0,formW,CGFLOAT_MAX)].height);
    t.frame=NSMakeRect(formX,*y,formW,h);
    [self.form addSubview:t];
    *y+=h+10;
}
- (void)row:(NSString *)title detail:(NSString *)detail control:(NSView *)control y:(CGFloat *)y {
    NSSize cs=control.frame.size;
    CGFloat textW=formW-cs.width-14;
    NSTextField *t=label(title,13,NSFontWeightMedium,ink(0xfffaf5,.95));
    t.frame=NSMakeRect(formX,*y,textW,18);
    [self.form addSubview:t];
    // VoiceOver reads the row title, not the internal key. Slider rows wrap
    // the slider and its value in a box; the label goes on the slider.
    NSView *target=control;
    for (NSView *v in control.subviews) if ([v isKindOfClass:NSSlider.class]) target=v;
    target.accessibilityLabel=title;
    if (target.identifier) t.identifier=[target.identifier stringByAppendingString:@".title"];
    CGFloat h=18;
    if (detail.length) {
        NSFont *f=[NSFont systemFontOfSize:11];
        NSTextField *d=[NSTextField wrappingLabelWithString:detail];
        d.font=f; d.textColor=ink(0xffffff,.52); d.selectable=NO;
        CGFloat dh=ceil([d.cell cellSizeForBounds:NSMakeRect(0,0,textW,CGFLOAT_MAX)].height);
        d.frame=NSMakeRect(formX,*y+20,textW,dh);
        [self.form addSubview:d];
        h=20+dh;
    }
    control.frame=NSMakeRect(formX+formW-cs.width,*y+(18-cs.height)/2,cs.width,cs.height);
    [self.form addSubview:control];
    *y+=MAX(h,cs.height)+16;
}
- (NSSwitch *)switchFor:(NSString *)key {
    NSSwitch *s=[[NSSwitch alloc] initWithFrame:NSZeroRect];
    s.controlSize=NSControlSizeSmall;
    [s sizeToFit];
    s.state=[prefs() boolForKey:key]?NSControlStateValueOn:NSControlStateValueOff;
    s.identifier=key; s.target=self; s.action=@selector(controlChanged:);
    return s;
}
- (NSPopUpButton *)popupFor:(NSString *)key items:(NSArray *)items {
    NSPopUpButton *p=[[NSPopUpButton alloc] initWithFrame:NSMakeRect(0,0,158,24) pullsDown:NO];
    p.controlSize=NSControlSizeSmall; p.font=[NSFont systemFontOfSize:12];
    [p addItemsWithTitles:items];
    NSInteger v=[prefs() integerForKey:key];
    if ([key isEqual:@"hudSize"]) v-=1;
    [p selectItemAtIndex:MAX(0,MIN((NSInteger)items.count-1,v))];
    p.identifier=key; p.target=self; p.action=@selector(controlChanged:);
    return p;
}
// Sliders work in whole percent; the stored value is derived from it.
- (NSView *)sliderFor:(NSString *)key min:(double)lo max:(double)hi value:(double)v {
    NSView *box=[[NSView alloc] initWithFrame:NSMakeRect(0,0,164,22)];
    NSSlider *s=[NSSlider sliderWithValue:v minValue:lo maxValue:hi target:self action:@selector(controlChanged:)];
    s.controlSize=NSControlSizeSmall; s.continuous=YES;
    s.frame=NSMakeRect(0,0,122,22); s.identifier=key;
    NSTextField *val=label(@"",12,NSFontWeightSemibold,ink(0xfffaf5,.9));
    val.frame=NSMakeRect(124,2,40,17); val.alignment=NSTextAlignmentRight; val.identifier=[key stringByAppendingString:@".value"];
    [box addSubview:s]; [box addSubview:val];
    [self updateSliderLabel:s];
    return box;
}
- (void)updateSliderLabel:(NSSlider *)s {
    NSTextField *val=nil;
    for (NSView *v in s.superview.subviews) if ([v.identifier hasSuffix:@".value"]) val=(NSTextField *)v;
    long p=lround(s.doubleValue);
    if ([s.identifier isEqual:@"shadowLift"]) val.stringValue=p==0?@"Off":[NSString stringWithFormat:@"%ld%%",lround(p/30.0*100)];
    else val.stringValue=p==0?@"Off":[NSString stringWithFormat:@"%ld%%",p];
}
- (void)controlChanged:(NSControl *)c {
    NSString *k=c.identifier;
    NSUserDefaults *d=prefs();
    if ([c isKindOfClass:NSSwitch.class]) [d setBool:((NSSwitch *)c).state==NSControlStateValueOn forKey:k];
    else if ([c isKindOfClass:NSPopUpButton.class]) {
        NSInteger i=((NSPopUpButton *)c).indexOfSelectedItem;
        [d setInteger:[k isEqual:@"hudSize"]?i+1:i forKey:k];
    } else if ([c isKindOfClass:NSSlider.class]) {
        NSSlider *s=(NSSlider *)c;
        long p=lround(s.doubleValue);
        if ([k isEqual:@"sharpen"]) [d setDouble:p/100.0 forKey:k];
        if ([k isEqual:@"deadzone"]) [d setDouble:p/100.0 forKey:k];
        if ([k isEqual:@"shadowLift"]) [d setDouble:(100-p)/100.0 forKey:k];
        [self updateSliderLabel:s];
    }
    if ([k isEqual:@"hud"]) [self syncDependents];
    [self refreshState];
}
// Overlay size and position only matter while the overlay is on.
- (void)syncDependents {
    BOOL on=[prefs() boolForKey:@"hud"];
    for (NSView *v in self.form.subviews) {
        NSString *i=v.identifier;
        if ([i isEqual:@"hudSize"] || [i isEqual:@"hudCenter"]) ((NSControl *)v).enabled=on;
        if ([i isEqual:@"hudSize.title"] || [i isEqual:@"hudCenter.title"]) v.alphaValue=on?1:.4;
    }
}
- (void)cardClicked:(ModeCard *)card { [self setMode:card.mode]; }
- (void)toolClicked:(NSButton *)b {
    SEL actions[]={@selector(verify:),@selector(showEffectiveSettings:),@selector(openLatestLog:),@selector(showLogs:),@selector(copyDiagnostics:),@selector(showInfo:)};
    [NSApp sendAction:actions[b.tag] to:self from:b];
}
- (void)buildTab:(NSInteger)tab keepScroll:(BOOL)keep {
    NSPoint offset=self.scroll.contentView.bounds.origin;
    for (NSView *v in [self.form.subviews copy]) [v removeFromSuperview];
    [self.form removeAllToolTips];
    CGFloat y=14;
    NSUserDefaults *d=prefs();
    // With Zver picked the game settings stay readable but greyed out: they
    // are build 404's and do not reach Zver.
    NSUInteger dimFrom=0;
    if ((tab==0 || tab==1) && zverPicked()) {
        [self section:[buildName() stringByAppendingString:@" is picked"] y:&y];
        [self paragraph:zverText() size:12 alpha:.86 y:&y];
        dimFrom=self.form.subviews.count;
    }
    if (tab==0) {
        [self section:@"Mode" y:&y];
        for (NSInteger m=0;m<3;m++) {
            ModeCard *c=[[ModeCard alloc] initWithFrame:NSMakeRect(formX+m*120,y,108,96)];
            c.mode=m; c.chosen=m==currentMode(); c.target=self; c.action=@selector(cardClicked:);
            c.toolTip=modeDescription(m);
            [self.form addSubview:c];
        }
        y+=108;
        [self paragraph:modeDescription(currentMode()) size:11.5 alpha:.7 y:&y];
        [self section:@"Frames" y:&y];
        [self row:@"Frame generation" detail:@"Adds a MetalFX in-between frame, doubling displayed FPS. Off lowers input delay." control:[self switchFor:@"frameGen"] y:&y];
        [self row:@"Upscaler" detail:@"MetalFX temporal is tested. Spatial and bilinear are lighter but shimmer more."
            control:[self popupFor:@"upscaler" items:@[@"MetalFX temporal",@"MetalFX spatial",@"Bilinear"]] y:&y];
        [self section:@"Image" y:&y];
        [self row:@"Sharpening" detail:@"Tested at 48%." control:[self sliderFor:@"sharpen" min:0 max:100 value:round([d doubleForKey:@"sharpen"]*100)] y:&y];
        [self row:@"Shadow lift" detail:@"Brightens dark areas. Tested at 43%." control:[self sliderFor:@"shadowLift" min:0 max:30 value:round((1-[d doubleForKey:@"shadowLift"])*100)] y:&y];
        [self row:@"Edge smoothing" detail:@"Contour is tested. Thin lines guards fine diagonals."
            control:[self popupFor:@"edgeAA" items:@[@"Off",@"Basic",@"Clean",@"Contour",@"Contour + thin lines"]] y:&y];
        [self section:@"Overlay" y:&y];
        [self row:@"Performance overlay" detail:@"Game and displayed FPS during play. You can also toggle it from the in-game settings." control:[self switchFor:@"hud"] y:&y];
        [self row:@"Overlay size" detail:nil control:[self popupFor:@"hudSize" items:@[@"1 · Smallest",@"2",@"3 · Tested",@"4",@"5",@"6 · Largest"]] y:&y];
        [self row:@"Overlay position" detail:nil control:[self popupFor:@"hudCenter" items:@[@"Top left",@"Top center"]] y:&y];
        [self syncDependents];
    } else if (tab==1) {
        [self section:@"Controller" y:&y];
        [self row:@"Stick dead zone" detail:@"Ignores small stick movement. Tested at 15%." control:[self sliderFor:@"deadzone" min:0 max:40 value:round([d doubleForKey:@"deadzone"]*100)] y:&y];
        [self row:@"Vibration" detail:@"Controller rumble. Off in the tested profile." control:[self switchFor:@"rumble"] y:&y];
        [self section:@"Keyboard and mouse" y:&y];
        [self row:@"Keyboard and mouse" detail:@"Use them as a stand-in controller. A connected controller still works." control:[self switchFor:@"keyboardMouse"] y:&y];
        [self section:@"Window" y:&y];
        [self row:@"Fill the screen" detail:@"Opens the game window as large as the screen allows." control:[self switchFor:@"windowFill"] y:&y];
        [self paragraph:@"Controller pairing and button layout are handled by macOS and the game itself." size:11 alpha:.45 y:&y];
    } else if (tab==2) {
        [self section:@"Starting" y:&y];
        [self row:@"Open the game right away" detail:@"Skips this screen. Hold Option while opening the launcher to see it." control:[self switchFor:@"autoPlay"] y:&y];
        [self row:@"Sound when ready" detail:@"Plays a sound when the game finishes loading." control:[self switchFor:@"readySound"] y:&y];
        [self section:@"After playing" y:&y];
        [self row:@"When the game closes" detail:nil control:[self popupFor:@"afterExit" items:@[@"Show the launcher",@"Quit the launcher"]] y:&y];
        [self section:@"Tools" y:&y];
        NSArray *tools=@[@"Verify Game Files",@"Effective Settings",@"Open Latest Log",@"Session Logs",@"Copy Diagnostics",@"About"];
        for (NSUInteger i=0;i<tools.count;i++) {
            NSButton *b=[NSButton buttonWithTitle:tools[i] target:self action:@selector(toolClicked:)];
            b.tag=i; b.controlSize=NSControlSizeRegular;
            b.frame=NSMakeRect(formX-4+(i%2)*(formW/2+4),y+(i/2)*36,formW/2+4,32);
            [self.form addSubview:b];
        }
        y+=3*36+8;
        [self paragraph:r7Picked()?@"VIctory-SebMac 1.0.0 · R7 candidate":[NSString stringWithFormat:@"Build 404 · runtime %@ · launcher %@",runtimeVersion(),launcherVersion] size:11 alpha:.45 y:&y];
    } else if (tab==3) {
        if (r7Picked()) [self paragraph:@"R7 is a release candidate. The historical results below do not measure R7." size:12 alpha:.9 y:&y];
        [self paragraph:self.builds[@"summary"] ?: @"Build data is missing." size:12 alpha:.82 y:&y];
        [self paragraph:[NSString stringWithFormat:@"%@ drives · %@",self.builds[@"drives"],self.builds[@"route"]] size:11 alpha:.45 y:&y];
        BuildsTable *t=[BuildsTable new];
        t.rows=self.builds[@"builds"];
        t.frame=NSMakeRect(formX-4,y,formW+8,24+t.rows.count*26);
        [self.form addSubview:t];
        [t layoutTips];
        y+=NSHeight(t.frame)+12;
        [self paragraph:@"FPS is the median game frame rate before frame generation. Worst is the longest single frame. Pauses counts display gaps over 100 ms in 43 seconds. Hover a row for notes." size:11 alpha:.5 y:&y];
        if (self.builds[@"older"]) [self paragraph:self.builds[@"older"] size:11 alpha:.5 y:&y];
    } else {
        if (!self.sessions) {
            [self paragraph:@"Reading session logs…" size:12 alpha:.6 y:&y];
            [self loadSessions];
        } else if (!self.sessions.count) {
            [self paragraph:@"No sessions yet. Your play history will show up here." size:12 alpha:.6 y:&y];
        } else {
            NSTimeInterval total=0; for (Session *s in self.sessions) total+=s.duration;
            [self paragraph:[NSString stringWithFormat:@"%lu recent sessions · %@ played",(unsigned long)self.sessions.count,durationText(total)] size:12 alpha:.82 y:&y];
            SessionsList *list=[SessionsList new];
            list.sessions=self.sessions; list.hover=-1;
            list.frame=NSMakeRect(formX-4,y,formW+8,self.sessions.count*46);
            [self.form addSubview:list];
            y+=NSHeight(list.frame)+10;
            [self paragraph:@"FPS is the median game frame rate once the world is loaded. Click a session to show its log in Finder." size:11 alpha:.5 y:&y];
        }
    }
    if (dimFrom) {
        NSArray *subs=self.form.subviews;
        for (NSUInteger i=dimFrom;i<subs.count;i++) { disableAll(subs[i]); ((NSView *)subs[i]).alphaValue=.4; }
    }
    CGFloat ch=NSHeight(self.scroll.contentView.bounds);
    self.form.frame=NSMakeRect(0,0,drawerWidth-1,MAX(y+8,ch));
    [self.scroll.contentView scrollToPoint:keep?offset:NSZeroPoint];
    [self.scroll reflectScrolledClipView:self.scroll.contentView];
    [self refreshState];
}
- (void)loadSessions {
    if (self.sessionsLoading) return;
    self.sessionsLoading=YES;
    NSInteger requestedBuild=buildIndex();
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
        NSMutableArray *list=[NSMutableArray new];
        for (NSString *p in logPaths(40)) { Session *s=parseSession(p); if (s) [list addObject:s]; }
        dispatch_async(dispatch_get_main_queue(), ^{
            self.sessionsLoading=NO;
            if (buildIndex()!=requestedBuild) { [self loadSessions]; return; }
            self.sessions=list;
            if (self.drawer && self.tab==4) [self buildTab:4 keepScroll:NO];
        });
    });
}

#pragma mark Window and app lifecycle

- (BOOL)windowShouldClose:(NSWindow *)sender {
    if (self.starting) { [sender orderOut:nil]; return NO; }
    return YES;
}
// While Zver runs the launcher stays open after its window closes, so a
// failed run can still say why; the Dock icon brings the window back.
- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)sender { (void)sender; return !self.starting && !self.zverRunning; }
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)app {
    (void)app;
    if (self.starting && self.player.isRunning) {
        int pid=currentPlayer();
        if (pid>1) [self showExisting:pid];
        else [self toast:@"The game is starting. Quit it from the game once it opens."];
        return NSTerminateCancel;
    }
    return NSTerminateNow;
}
- (void)beginPanel {
    [self closeDrawer];
    self.starting=YES;
    self.playButton.hidden=YES;
    self.modeSwitch.enabled=NO; [self.modeSwitch setNeedsDisplay:YES]; [self.modeSwitch.window invalidateCursorRectsForView:self.modeSwitch];
    self.gear.enabled=NO; self.options.enabled=NO; self.testedPill.enabled=NO;
    self.status.hidden=NO;
    self.phase=@"Checking game files";
    self.status.stringValue=@"Checking game files…";
    self.subtitle.stringValue=@"The first start takes about a minute";
    [self.loader startAnimation:nil];
    [self.panel standardWindowButton:NSWindowCloseButton].enabled=NO;
}
// Hiding the panel does not stop watching the log: a first start can take
// longer than the panel stays up, and the ready sound and the crash report
// both depend on seeing the game reach the world.
- (void)hidePanel {
    [self.busyTimer invalidate]; self.busyTimer=nil;
    [self.loader stopAnimation:nil];
    [self.panel orderOut:nil];
    self.drawer=nil; self.tabs=nil; self.scroll=nil; self.form=nil; self.resetButton=nil; self.toast=nil;
    self.panel=nil; self.art=nil; self.loader=nil; self.status=nil; self.subtitle=nil;
    self.options=nil; self.gear=nil; self.playButton=nil; self.modeSwitch=nil; self.testedPill=nil;
    if (self.player.isRunning) [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
}
- (void)watchLogEvery:(NSTimeInterval)seconds {
    [self.timer invalidate];
    self.timer=[NSTimer scheduledTimerWithTimeInterval:seconds target:self selector:@selector(poll:) userInfo:nil repeats:YES];
}
- (void)stopWatching { [self.timer invalidate]; self.timer=nil; }
- (void)poll:(NSTimer *)sender {
    (void)sender;
    NSTimeInterval elapsed=-self.started.timeIntervalSinceNow;
    if (self.logPath) {
        NSString *s=tailOf(self.logPath,196608);
        if ([s containsString:@"metal frame summary frame="]) {
            self.loaded=YES;
            [self stopWatching];
            if ([prefs() boolForKey:@"readySound"]) [[NSSound soundNamed:@"Glass"] play];
            if (self.panel) [self hidePanel];
            return;
        }
        if ([s containsString:@"rosetta error:"]) self.phase=@"Checking session log";
        else if ([s containsString:@"victory_gpu::"]) self.phase=@"Preparing graphics";
        else self.phase=@"Starting game";
    }
    if (!self.panel) return;
    long t=lround(elapsed);
    self.status.stringValue=[NSString stringWithFormat:@"%@…  %ld:%02ld",self.phase,t/60,t%60];
    // A slow start must not leave a panel over the game or kill a loading
    // process. Keep watching, less often, for the game to reach the world.
    if (elapsed>55) { [self hidePanel]; [self watchLogEvery:2]; }
}
- (void)report:(NSString *)why {
    [self hidePanel];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    [NSApp activate];
    NSAlert *a=[NSAlert new];
    a.messageText=self.loaded ? @"The game session ended unexpectedly" : @"VIctory Metal could not start";
    a.informativeText=why.length ? why : @"The player stopped before it was ready.";
    [a addButtonWithTitle:@"Close"];
    if (self.logPath) [a addButtonWithTitle:@"Show Log"];
    if (!isTested()) [a addButtonWithTitle:@"Restore Tested Settings"];
    NSModalResponse r=[a runModal];
    if (r==NSAlertSecondButtonReturn && self.logPath) [NSWorkspace.sharedWorkspace selectFile:self.logPath inFileViewerRootedAtPath:@""];
    else if ((r==NSAlertSecondButtonReturn && !self.logPath) || r==NSAlertThirdButtonReturn)
        for (NSString *k in testedDefaults()) [prefs() removeObjectForKey:k];
}
- (void)showExisting:(int)pid {
    NSRunningApplication *app=[NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (app) { [app unhide]; [app activateWithOptions:NSApplicationActivateAllWindows]; }
}
- (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)visible {
    (void)sender; (void)visible;
    int pid=currentPlayer();
    if (pid>1) [self showExisting:pid];
    else if (self.panel) { [self.panel deminiaturize:nil]; [self.panel makeKeyAndOrderFront:nil]; }
    else if (!self.starting) [self showHome];
    return NO;
}
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    (void)note;
    registerDefaults();
    NSData *json=[NSData dataWithContentsOfFile:[NSBundle.mainBundle pathForResource:@"Builds" ofType:@"json"]];
    self.builds=json ? [NSJSONSerialization JSONObjectWithData:json options:0 error:NULL] : nil;
    NSArray *args=NSProcessInfo.processInfo.arguments;
    NSUInteger snap=[args indexOfObject:@"--snapshot"];
    self.snapshotMode=snap!=NSNotFound && snap+1<args.count;
    int pid=self.snapshotMode ? 0 : currentPlayer();
    if (pid>1) { [self showExisting:pid]; [NSApp terminate:nil]; return; }
    [self installMenu];
    [self showHome];
    if (self.snapshotMode) { [self snapshots:args[snap+1]]; return; }
    BOOL option=(NSEvent.modifierFlags & NSEventModifierFlagOption)!=0;
    if ([args containsObject:@"--play"] || ([prefs() boolForKey:@"autoPlay"] && !option && ![args containsObject:@"--home"])) [self play:nil];
}

#pragma mark Snapshots for review

- (void)snap:(NSString *)name dir:(NSString *)dir {
    NSView *v=self.panel.contentView;
    [v layoutSubtreeIfNeeded]; [v displayIfNeeded];
    NSBitmapImageRep *rep=[v bitmapImageRepForCachingDisplayInRect:v.bounds];
    [v cacheDisplayInRect:v.bounds toBitmapImageRep:rep];
    [[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:[dir stringByAppendingPathComponent:[name stringByAppendingString:@".png"]] atomically:YES];
}
- (void)snapshots:(NSString *)dir {
    self.panel.alphaValue=0;
    [NSFileManager.defaultManager createDirectoryAtPath:dir withIntermediateDirectories:YES attributes:nil error:NULL];
    [self loadSessions];
    __block double t=.6;
    void (^at)(dispatch_block_t)=^(dispatch_block_t b){ dispatch_after(dispatch_time(DISPATCH_TIME_NOW,(int64_t)(t*NSEC_PER_SEC)),dispatch_get_main_queue(),b); t+=.5; };
    at(^{ [self snap:@"home" dir:dir]; });
    NSArray *names=@[@"graphics",@"controls",@"launcher",@"builds",@"sessions"];
    for (NSInteger i=0;i<5;i++) at(^{ self.tab=i; [self openDrawerTab:i]; if (i==4) return; [self snap:names[i] dir:dir]; });
    t+=2.5;
    at(^{ [self buildTab:4 keepScroll:NO]; [self snap:@"sessions" dir:dir]; [self closeDrawer]; });
    // Zver picked, drawn without changing the saved choice.
    at(^{
        for (NSView *v in [self.art.subviews copy]) if ([v isKindOfClass:Drawer.class]) [v removeFromSuperview];
        buildShown=1; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-zver" dir:dir];
        buildShown=2; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r1" dir:dir];
        buildShown=4; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r3" dir:dir];
        buildShown=5; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r4" dir:dir];
        buildShown=6; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r5" dir:dir];
        buildShown=7; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r6" dir:dir];
        buildShown=8; [self refreshState]; [self refreshSubtitle];
        [self snap:@"home-r7" dir:dir];
        buildShown=1; [self refreshState]; [self refreshSubtitle];
    });
    at(^{ self.tab=0; [self openDrawerTab:0]; [self snap:@"graphics-zver" dir:dir]; });
    at(^{ [self openDrawerTab:1]; [self snap:@"controls-zver" dir:dir]; [self closeDrawer]; buildShown=-1; [self refreshState]; [self refreshSubtitle]; });
    at(^{
        [self.drawer removeFromSuperview];
        for (NSView *v in self.art.subviews) if ([v isKindOfClass:Drawer.class]) [v removeFromSuperview];
        [self beginPanel]; self.phase=@"Preparing graphics"; self.started=[NSDate dateWithTimeIntervalSinceNow:-31];
        self.status.stringValue=@"Preparing graphics…  0:31";
        [self snap:@"loading" dir:dir];
        self.starting=NO;
        [NSApp terminate:nil];
    });
}

- (void)playZver {
    NSString *path=r7Picked()?r7Script():[NSBundle.mainBundle pathForResource:(r6Picked()?@"ZverR6":r5Picked()?@"ZverR5":r4Picked()?@"ZverR4":r3Picked()?@"ZverR3":r2Picked()?@"ZverR2":r1Picked()?@"ZverR1":@"ZverLaunch") ofType:@"sh"];
    if (!path) { [self report:@"The Zver launch script is missing."]; return; }
    NSPipe *pipe=[NSPipe pipe];
    NSTask *p=r7Picked()?r7Task(pipe,NO):task(@"/bin/sh",@[path],pipe);
    self.player=p;
    NSError *err=nil;
    if (![p launchAndReturnError:&err]) { self.player=nil; [self report:err.localizedDescription]; return; }
    // The game's own output goes to its log; the pipe gets only the script's
    // few lines (its checks and the log's path).
    self.busy=YES; self.zverRunning=YES;
    self.playButton.enabled=NO; self.buildButton.enabled=NO;
    [self refreshSubtitle];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^{
        NSData *data=[pipe.fileHandleForReading readDataToEndOfFile];
        [p waitUntilExit];
        int rc=p.terminationStatus;
        NSString *output=[[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding] ?: @"";
        if (output.length>2000) output=[output substringFromIndex:output.length-2000];
        dispatch_async(dispatch_get_main_queue(), ^{
            self.player=nil; self.busy=NO; self.zverRunning=NO;
            self.playButton.enabled=YES; self.buildButton.enabled=YES;
            [self refreshSubtitle];
            if (rc!=0) {
                [NSApp activate];
                NSAlert *a=[NSAlert new];
                a.messageText=@"Zver could not start or exited with an error";
                a.informativeText=output.length ? output : @"See the Zver runs folder for details.";
                [a runModal];
            }
        });
    });
}

#pragma mark Play

- (void)play:(id)sender {
    (void)sender;
    if (self.starting || self.player) return;
    int pid=currentPlayer();
    if (pid>1) { [self showExisting:pid]; return; }
    if (bottleBusy(YES)) {
        if (!self.busy) { self.busy=YES; [self refreshSubtitle]; }
        NSAlert *busy=[NSAlert new];
        busy.messageText=@"Another session is using VIctory";
        busy.informativeText=@"A game or test is running in the VIctory bottle. You can play once it closes.";
        if (self.panel) [busy beginSheetModalForWindow:self.panel completionHandler:nil]; else [busy runModal];
        return;
    }
    // The build picker in the bottom bar decides, for Play, Return, ⌘P and
    // auto-play alike. A busy bottle got the alert above for both builds.
    if (zverPicked()) {
        if (!self.panel) [self showHome];
        [self closeDrawer];
        [self playZver];
        return;
    }
    if (!self.panel) [self showHome];
    [self beginPanel];
    self.started=[NSDate date];
    self.logPath=nil; self.lastMessage=nil; self.loaded=NO;
    NSPipe *pipe=[NSPipe pipe];
    NSTask *p=task(@"/bin/sh",[@[script()] arrayByAddingObjectsFromArray:overrides()],pipe);
    self.player=p;
    NSError *err=nil;
    if (![p launchAndReturnError:&err]) {
        self.player=nil; self.starting=NO;
        [self report:err.localizedDescription];
        [self sessionFinished];
        return;
    }
    [self watchLogEvery:.4];
    NSString *logPrefix=[@"Log " stringByAppendingString:root()];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^{
        // A line may span several pipe reads. Consume stdout only. The game
        // writes its detailed log to disk and keeps ownership of the save.
        FILE *fin=fdopen(dup(pipe.fileHandleForReading.fileDescriptor),"r");
        char *buf=NULL; size_t cap=0;
        if (fin) {
            while (getline(&buf,&cap,fin)>0) {
                @autoreleasepool {
                    NSString *line=[[NSString stringWithUTF8String:buf] ?: @"" stringByTrimmingCharactersInSet:NSCharacterSet.newlineCharacterSet];
                    if (!line.length) continue;
                    dispatch_async(dispatch_get_main_queue(), ^{
                        if ([line hasPrefix:logPrefix]) self.logPath=[line substringFromIndex:4];
                        else self.lastMessage=line;
                    });
                }
            }
            free(buf); fclose(fin);
        } else [pipe.fileHandleForReading readDataToEndOfFile];
        [p waitUntilExit];
        int rc=p.terminationStatus;
        dispatch_async(dispatch_get_main_queue(), ^{
            [self stopWatching];
            [self hidePanel];
            if (rc==70) [self report:@"Rosetta reported an error. The session log contains the details."];
            else if (rc!=0) [self report:self.lastMessage];
            [self sessionFinished];
        });
    });
}
- (void)sessionFinished {
    self.player=nil; self.starting=NO; self.loaded=NO; self.sessions=nil;
    if ([prefs() integerForKey:@"afterExit"]==1) { [NSApp terminate:nil]; return; }
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    [self showHome];
    [NSApp activate];
}
@end

int main(int argc,const char **argv) {
    @autoreleasepool {
        registerDefaults();
        if (argc==2 && !strcmp(argv[1],"--current-player")) { printf("%d\n",currentPlayer()); return 0; }
        if (argc==2 && (!strcmp(argv[1],"--check") || !strcmp(argv[1],"--print-tested-settings") || !strcmp(argv[1],"--print-settings"))) {
            int rc=0;
            NSArray *args=!strcmp(argv[1],"--check") ? @[script(),@"--check"] : @[script(),@"--print-settings"];
            if (!strcmp(argv[1],"--print-settings")) args=[args arrayByAddingObjectsFromArray:overrides()];
            fputs(readProcess(@"/bin/sh",args,&rc).UTF8String,stdout);
            return rc;
        }
        if (argc==2 && !strcmp(argv[1],"--overrides")) { for (NSString *o in overrides()) printf("%s\n",o.UTF8String); return 0; }
        if (argc==3 && !strcmp(argv[1],"--inspect-r7-log")) {
            Session *s=parseSession([NSString stringWithUTF8String:argv[2]]);
            if (!s) return 1;
            printf("R7 log parsed  %.2f fps\n",s.fps);
            return 0;
        }
        if (argc==2 && !strcmp(argv[1],"--list-builds")) {
            [NSApplication sharedApplication];
            NSMenu *m=[NSMenu new];
            Player *delegate=[Player new];
            [delegate addBuildsToMenu:m];
            for (NSMenuItem *i in m.itemArray) printf("%ld %s\n",(long)i.tag,i.title.UTF8String);
            return 0;
        }
        if (argc==3 && !strcmp(argv[1],"--dry-run") && !strcmp(argv[2],"R7")) {
            buildShown=8;
            if (!r7Picked() || !r7Script()) return 2;
            NSPipe *pipe=[NSPipe pipe];
            NSTask *t=r7Task(pipe,YES);
            if (![t launchAndReturnError:NULL]) return 3;
            NSData *data=[pipe.fileHandleForReading readDataToEndOfFile];
            [t waitUntilExit];
            fwrite(data.bytes,1,data.length,stdout);
            return t.terminationStatus;
        }
        BOOL ok=argc==1 || (argc==2 && !strcmp(argv[1],"--home")) || (argc==2 && !strcmp(argv[1],"--play")) || (argc==3 && !strcmp(argv[1],"--snapshot"));
        if (!ok) return 2;
        [NSApplication sharedApplication];
        BOOL snapshot=argc==3;
        [NSApp setActivationPolicy:snapshot?NSApplicationActivationPolicyAccessory:NSApplicationActivationPolicyRegular];
        __attribute__((objc_precise_lifetime)) Player *delegate=[Player new];
        NSApp.delegate=delegate;
        [NSApp run];
    }
    return 0;
}
