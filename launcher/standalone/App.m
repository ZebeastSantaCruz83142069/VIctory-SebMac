// VIctory-SebMac 1.0.0, based on the R6 launcher.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#include <stdio.h>
#include <string.h>
#import "Identity.h"

static const CGFloat sceneWidth=836, sceneHeight=526, barHeight=56;

// The app's own bundle identifier gives it a separate defaults domain.
static NSUserDefaults *prefs(void) { return NSUserDefaults.standardUserDefaults; }
static const NSInteger newest=8; // R6 picker tags were 5, 6 and 7 for R4, R5 and R6.
static BOOL validBuild(NSInteger tag) { return tag>=5 && tag<=newest; }
static NSInteger buildIndex(void) {
    NSInteger tag=[prefs() integerForKey:@"build"];
    return validBuild(tag) ? tag : newest;
}
static NSString *releaseID(NSInteger tag) { return [NSString stringWithFormat:@"R%ld",(long)tag-1]; }
static NSString *titleForBuild(NSInteger tag) {
    return tag==newest ? @"VIctory-SebMac 1.0.0" : [@"Zver " stringByAppendingString:releaseID(tag)];
}
static NSString *buildName(void) { return titleForBuild(buildIndex()); }
static NSString *script(NSInteger tag) {
    return [NSBundle.mainBundle pathForResource:[@"Zver" stringByAppendingString:releaseID(tag)] ofType:@"sh"];
}
static NSString *logDir(void) {
    NSString *folder=@[@"zver-r4-release",@"zver-r5",@"zver-r6",@"VIctory-SebMac-R7-dev"][buildIndex()-5];
    NSString *base=[NSHomeDirectory() stringByAppendingPathComponent:@"Library/Application Support/VIctory-SebMac"];
    NSDictionary *env=NSProcessInfo.processInfo.environment;
    NSString *legacy=env[@"SEBMAC_LEGACY_ROOT"] ?: [base stringByAppendingPathComponent:@"legacy"];
    NSString *runtime=buildIndex()==newest ? (env[@"SEBMAC_RUNTIME"] ?: [base stringByAppendingPathComponent:@"runtime-dev"]) :
        [legacy stringByAppendingPathComponent:folder];
    return [runtime stringByAppendingPathComponent:@"runs"];
}
static BOOL bottleBusy(void) {
    NSString *lock=[NSHomeDirectory() stringByAppendingPathComponent:@"Library/Caches/victory-macos/harness/wine.lock"];
    return [NSFileManager.defaultManager fileExistsAtPath:lock];
}
static NSArray<NSString *> *logPaths(NSUInteger limit) {
    NSArray *names=[[NSFileManager.defaultManager contentsOfDirectoryAtPath:logDir() error:NULL]
        filteredArrayUsingPredicate:[NSPredicate predicateWithFormat:@"SELF MATCHES '[0-9]{8}_.*[.]log'"]];
    names=[[names sortedArrayUsingSelector:@selector(compare:)] reverseObjectEnumerator].allObjects;
    NSMutableArray *out=[NSMutableArray new];
    for (NSString *n in names) { if (out.count>=limit) break; [out addObject:[logDir() stringByAppendingPathComponent:n]]; }
    return out;
}

static NSTask *playerTask(NSInteger tag, BOOL dry, NSPipe *pipe) {
    NSString *path=script(tag);
    if (!path) return nil;
    NSTask *p=[NSTask new];
    p.executableURL=[NSURL fileURLWithPath:@"/bin/sh"];
    p.arguments=@[path];
    NSMutableDictionary *env=[NSProcessInfo.processInfo.environment mutableCopy];
    if (tag==newest) {
        // Keep shell experiments out of the release profile.
        for (NSString *k in env.allKeys)
            if ([k hasPrefix:@"VICTORY_"] || [k hasPrefix:@"WINE"] || [k hasPrefix:@"FORJAVI_"] || [k hasPrefix:@"MTL_"] || [k hasPrefix:@"ZV_"])
                [env removeObjectForKey:k];
    }
    env[@"FORJAVI_DRY_RUN"]=dry ? @"1" : @"0";
    p.environment=env;
    p.standardOutput=pipe;
    p.standardError=pipe;
    p.standardInput=NSFileHandle.fileHandleWithNullDevice;
    return p;
}
static NSString *preview(NSInteger tag,int *status) {
    NSPipe *pipe=[NSPipe pipe];
    NSTask *p=playerTask(tag,YES,pipe);
    NSError *e=nil;
    if (![p launchAndReturnError:&e]) { *status=126; return e.localizedDescription ?: @"Missing launch script"; }
    NSData *out=[pipe.fileHandleForReading readDataToEndOfFile];
    [p waitUntilExit];
    *status=p.terminationStatus;
    return [[NSString alloc] initWithData:out encoding:NSUTF8StringEncoding] ?: @"";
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

// Play starts the release selected in the bottom bar.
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
    centered(@"VIctory-SebMac",attrs(17,NSFontWeightHeavy,ink(0xfff8f7,1),3.05),166.5,239);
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
@property(strong) BuildButton *buildButton;
@property(strong) NSTextField *subtitle;
@property(strong) Toast *toast;
@property(strong) NSTask *player;
@property(strong) NSTimer *busyTimer;
@property BOOL busy, previewing;
@end

@implementation HomeWindow
- (BOOL)canBecomeKeyWindow { return YES; }
@end

@implementation Player

#pragma mark Menus and tools

- (NSMenuItem *)item:(NSMenu *)m title:(NSString *)t action:(SEL)a key:(NSString *)k {
    NSMenuItem *i=[m addItemWithTitle:t action:a keyEquivalent:k];
    if (a && [self respondsToSelector:a]) i.target=self;
    return i;
}
- (void)addBuildsToMenu:(NSMenu *)menu {
    for (NSInteger tag=newest;tag>=5;tag--)
        [self item:menu title:titleForBuild(tag) action:@selector(pickBuild:) key:@""].tag=tag;
}
- (void)installMenu {
    NSMenu *bar=[NSMenu new];
    NSMenu *app=[[NSMenu alloc] initWithTitle:@"VIctory-SebMac"];
    [bar addItemWithTitle:@"VIctory-SebMac" action:NULL keyEquivalent:@""].submenu=app;
    [self item:app title:@"About VIctory-SebMac" action:@selector(showInfo:) key:@""];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Settings…" action:@selector(toggleSettings:) key:@","];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Hide VIctory-SebMac" action:@selector(hide:) key:@"h"];
    NSMenuItem *others=[self item:app title:@"Hide Others" action:@selector(hideOtherApplications:) key:@"h"];
    others.keyEquivalentModifierMask=NSEventModifierFlagCommand|NSEventModifierFlagOption;
    [self item:app title:@"Show All" action:@selector(unhideAllApplications:) key:@""];
    [app addItem:NSMenuItem.separatorItem];
    [self item:app title:@"Quit VIctory-SebMac" action:@selector(terminate:) key:@"q"];
    NSMenu *game=[[NSMenu alloc] initWithTitle:@"Game"];
    [bar addItemWithTitle:@"Game" action:NULL keyEquivalent:@""].submenu=game;
    [self item:game title:@"Play" action:@selector(play:) key:@"p"];
    [game addItem:NSMenuItem.separatorItem];
    [self addBuildsToMenu:game];
    [game addItem:NSMenuItem.separatorItem];
    [self item:game title:@"Show Effective Settings" action:@selector(showEffectiveSettings:) key:@""];
    [game addItem:NSMenuItem.separatorItem];
    [self item:game title:@"Open Latest Log" action:@selector(openLatestLog:) key:@"l"];
    NSMenuItem *logs=[self item:game title:@"Show Session Logs" action:@selector(showLogs:) key:@"l"];
    logs.keyEquivalentModifierMask=NSEventModifierFlagCommand|NSEventModifierFlagShift;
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
- (BOOL)validateMenuItem:(NSMenuItem *)item {
    if (item.action==@selector(pickBuild:)) item.state=item.tag==buildIndex();
    if (item.action==@selector(play:) || item.action==@selector(pickBuild:) || item.action==@selector(showEffectiveSettings:))
        return !self.player && !self.previewing;
    return YES;
}
- (void)more:(ActionButton *)button {
    NSMenu *m=[NSMenu new];
    [self item:m title:@"Settings…" action:@selector(toggleSettings:) key:@","];
    [self item:m title:@"Show Effective Settings" action:@selector(showEffectiveSettings:) key:@""];
    [m addItem:NSMenuItem.separatorItem];
    [self item:m title:@"Open Latest Log" action:@selector(openLatestLog:) key:@"l"];
    [self item:m title:@"Show Session Logs" action:@selector(showLogs:) key:@""];
    [m addItem:NSMenuItem.separatorItem];
    [self item:m title:@"About VIctory-SebMac" action:@selector(showInfo:) key:@""];
    [m addItemWithTitle:@"Quit VIctory-SebMac" action:@selector(terminate:) keyEquivalent:@"q"].target=NSApp;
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
    if (self.previewing || self.player) return;
    if (!validBuild(item.tag) || item.tag==buildIndex()) return;
    [prefs() setInteger:item.tag forKey:@"build"];
    [self refreshState];
    [self toast:buildName()];
}
- (void)showLogs:(id)sender {
    (void)sender;
    if (![NSWorkspace.sharedWorkspace openURL:[NSURL fileURLWithPath:logDir() isDirectory:YES]]) NSBeep();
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
    [NSApp orderFrontStandardAboutPanelWithOptions:@{
        NSAboutPanelOptionApplicationName:@"VIctory-SebMac",
        NSAboutPanelOptionApplicationVersion:@"1.0.0",
        NSAboutPanelOptionVersion:@"R7"}];
}
- (void)toggleSettings:(id)sender {
    NSAlert *a=[NSAlert new];
    a.messageText=@"VIctory-SebMac Settings";
    a.informativeText=@"R7 copies your local seed once at first play. Later R7 saves stay separate. R4–R6 keep their original saves. Hold Option at startup to skip automatic play.";
    NSButton *autoPlay=[NSButton checkboxWithTitle:@"Play the selected release on launch" target:nil action:NULL];
    NSButton *quit=[NSButton checkboxWithTitle:@"Quit the launcher after playing" target:nil action:NULL];
    autoPlay.state=[prefs() boolForKey:@"autoPlay"];
    quit.state=[prefs() boolForKey:@"afterExit"];
    NSStackView *stack=[NSStackView stackViewWithViews:@[autoPlay,quit]];
    stack.orientation=NSUserInterfaceLayoutOrientationVertical;
    stack.alignment=NSLayoutAttributeLeading;
    [stack setFrameSize:stack.fittingSize];
    a.accessoryView=stack;
    [a addButtonWithTitle:@"Save"]; [a addButtonWithTitle:@"Cancel"];
    if ([a runModal]==NSAlertFirstButtonReturn) {
        [prefs() setBool:autoPlay.state==NSControlStateValueOn forKey:@"autoPlay"];
        [prefs() setBool:quit.state==NSControlStateValueOn forKey:@"afterExit"];
    }
}
- (void)showEffectiveSettings:(id)sender {
    if (self.player || self.previewing) return;
    NSInteger tag=buildIndex();
    self.previewing=YES;
    [self refreshState];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^{
        int rc=0;
        NSString *text=preview(tag,&rc);
        dispatch_async(dispatch_get_main_queue(), ^{
            self.previewing=NO;
            [self refreshState];
            [self showText:text title:rc ? @"Dry run failed" : @"Effective settings" info:titleForBuild(tag)];
        });
    });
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
- (void)toast:(NSString *)text {
    if (!self.panel.isVisible) return;
    if (!self.toast) { self.toast=[Toast new]; }
    self.toast.text=text;
    CGFloat w=ceil([text sizeWithAttributes:attrs(12.5,NSFontWeightSemibold,NSColor.whiteColor,0)].width)+36;
    self.toast.frame=NSMakeRect(round((sceneWidth-w)/2),sceneHeight-62,w,30);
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
    self.panel.title=@"VIctory-SebMac 1.0.0";
    self.panel.titleVisibility=NSWindowTitleHidden;
    self.panel.titlebarAppearsTransparent=YES;
    self.panel.titlebarSeparatorStyle=NSTitlebarSeparatorStyleNone;
    self.panel.appearance=[NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    self.panel.backgroundColor=ink(0x101019,1);
    self.panel.releasedWhenClosed=NO;
    self.panel.movableByWindowBackground=YES;
    self.panel.delegate=self;
    self.panel.frameAutosaveName=@"VIctorySebMacHome";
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

    self.subtitle=label(@"",11.5,NSFontWeightMedium,ink(0xfff3ea,.72));
    self.subtitle.frame=NSMakeRect(30,106,270,18);
    self.subtitle.alignment=NSTextAlignmentCenter;
    self.subtitle.lineBreakMode=NSLineBreakByTruncatingTail;
    [v addSubview:self.subtitle];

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
    self.buildButton=[BuildButton new];
    self.buildButton.target=self; self.buildButton.action=@selector(buildMenu:);
    self.buildButton.toolTip=@"Choose the build Play starts";
    [v addSubview:self.buildButton];

    self.panel.autorecalculatesKeyViewLoop=YES;
    self.busy=bottleBusy();
    [self refreshState];
    self.busyTimer=[NSTimer scheduledTimerWithTimeInterval:3 target:self selector:@selector(watchBottle:) userInfo:nil repeats:YES];
    self.busyTimer.tolerance=1;
    if (![self.panel setFrameUsingName:@"VIctorySebMacHome"]) [self.panel center];
    [self.panel makeKeyAndOrderFront:nil];
    [NSApp activate];
}
- (void)watchBottle:(NSTimer *)t {
    if (self.player) return;
    BOOL busy=bottleBusy();
    if (busy!=self.busy) { self.busy=busy; [self refreshSubtitle]; }
}
- (void)refreshSubtitle {
    if (self.previewing) self.subtitle.stringValue=@"Checking release…";
    else if (self.player) self.subtitle.stringValue=@"Game session in progress";
    else if (self.busy) self.subtitle.stringValue=@"Another session is using VIctory";
    else self.subtitle.stringValue=buildName();
}
- (void)refreshState {
    self.art.chips=@[@"720p → 1080p",@"MetalFX temporal",@"2× Frame Generation"];
    [self.art setNeedsDisplay:YES];
    self.playButton.enabled=self.buildButton.enabled=!self.player && !self.previewing;
    CGFloat bw=self.buildButton.preferredWidth;
    self.buildButton.frame=NSMakeRect(736-bw,14,bw,28);
    [self.buildButton setNeedsDisplay:YES];
    [self refreshSubtitle];
}
- (void)report:(NSString *)why {
    NSAlert *a=[NSAlert new];
    a.messageText=@"VIctory-SebMac launch or session failed";
    a.informativeText=why;
    [a runModal];
}
- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)app { return !self.player; }
- (BOOL)applicationShouldHandleReopen:(NSApplication *)app hasVisibleWindows:(BOOL)visible {
    if (!visible) [self showHome];
    return YES;
}
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    [self installMenu];
    [self showHome];
    BOOL option=(NSEvent.modifierFlags & NSEventModifierFlagOption)!=0;
    if ([NSProcessInfo.processInfo.arguments containsObject:@"--play"] || ([prefs() boolForKey:@"autoPlay"] && !option))
        [self play:nil];
}
- (void)play:(id)sender {
    if (self.player || self.previewing) return;
    if (bottleBusy()) { [self toast:@"Another session is using VIctory"]; return; }
    NSPipe *pipe=[NSPipe pipe];
    NSTask *p=playerTask(buildIndex(),NO,pipe);
    if (!p) { [self report:@"The launch script is missing."]; return; }
    self.player=p;
    NSError *err=nil;
    if (![p launchAndReturnError:&err]) { self.player=nil; [self report:err.localizedDescription]; return; }
    // The game's own output goes to its log; the pipe gets only the script's
    // few lines (its checks and the log's path).
    [self refreshState];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^{
        NSData *data=[pipe.fileHandleForReading readDataToEndOfFile];
        [p waitUntilExit];
        int rc=p.terminationStatus;
        NSString *output=[[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding] ?: @"";
        if (output.length>2000) output=[output substringFromIndex:output.length-2000];
        dispatch_async(dispatch_get_main_queue(), ^{
            self.player=nil;
            self.busy=bottleBusy();
            [self refreshState];
            if (rc!=0) {
                [self showHome];
                [NSApp activate];
                [self report:output.length ? output : @"See the session log for details."];
            } else if ([prefs() boolForKey:@"afterExit"]) [NSApp terminate:nil];
            else [self showHome];
        });
    });
}
@end

int main(int argc,const char **argv) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"build":@(newest),@"autoPlay":@NO,@"afterExit":@NO}];
        if (argc==2 && !strcmp(argv[1],"--version")) { puts("VIctory-SebMac 1.0.0"); return 0; }
        BOOL dry=[NSProcessInfo.processInfo.environment[@"FORJAVI_DRY_RUN"] isEqual:@"1"];
        if (argc>=2 && (!strcmp(argv[1],"--dry-run") || !strcmp(argv[1],"--check") ||
                         !strcmp(argv[1],"--print-settings"))) dry=YES;
        if (dry && argc<=3) {
            NSInteger tag=buildIndex();
            if (argc==3) {
                NSString *requested=[[NSString stringWithUTF8String:argv[2]] uppercaseString];
                for (tag=newest;tag>=5;tag--) if ([releaseID(tag) isEqual:requested]) break;
                if (!validBuild(tag)) return 2;
            }
            int rc=0;
            NSString *result=preview(tag,&rc);
            fputs(result.UTF8String,stdout);
            return rc;
        }
        if (argc!=1 && !(argc==2 && !strcmp(argv[1],"--play"))) {
            fputs("Usage: VIctory-SebMac [--version | --play | --dry-run [R4|R5|R6|R7]]\n",stderr);
            return 2;
        }
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        __attribute__((objc_precise_lifetime)) Player *delegate=[Player new];
        NSApp.delegate=delegate;
        [NSApp run];
    }
    return 0;
}
