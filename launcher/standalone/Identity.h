#import <AppKit/AppKit.h>
static NSColor *ink(unsigned c, CGFloat a) {
    return [NSColor colorWithSRGBRed:((c>>16)&255)/255.0 green:((c>>8)&255)/255.0 blue:(c&255)/255.0 alpha:a];
}
static void poly(NSBezierPath *p, NSPoint v[], int n) {
    [p moveToPoint:v[0]];
    for (int j=1;j<n;j++) [p lineToPoint:v[j]];
    [p closePath];
}
static void palm(CGFloat x,CGFloat y,CGFloat scale,CGFloat tilt,CGFloat phase) {
    [NSGraphicsContext saveGraphicsState];
    NSAffineTransform *m=[NSAffineTransform transform];
    [m translateXBy:x yBy:y]; [m scaleBy:scale]; [m rotateByDegrees:tilt]; [m concat];
    NSBezierPath *p=NSBezierPath.bezierPath;
    [p moveToPoint:NSMakePoint(-4,0)];
    [p curveToPoint:NSMakePoint(16,-226) controlPoint1:NSMakePoint(3,-66) controlPoint2:NSMakePoint(11,-104)];
    [p lineToPoint:NSMakePoint(39,-226)];
    [p curveToPoint:NSMakePoint(4,0) controlPoint1:NSMakePoint(28,-127) controlPoint2:NSMakePoint(9,-44)];
    [p closePath]; [p fill];
    // Layered, drooping fronds in the negative space of the letter.
    for(int i=0;i<11;i++) {
        CGFloat a=2*M_PI*i/11+phase;
        CGFloat dx=cos(a)*(58+22*sin(i*51+phase));
        CGFloat dy=sin(a)*(45+11*cos(i*25+phase))-26;
        CGFloat lift=24+14*sin(i*34);
        CGFloat width=6+2*cos(i*37+phase);
        NSBezierPath *leaf=NSBezierPath.bezierPath;
        [leaf moveToPoint:NSZeroPoint];
        for(int side=-1;side<=1;side+=2){
            for(int j=0;j<=34;j++) {
                CGFloat t=(side<0?j:34-j)/34.;
                CGFloat w=side*width*sin(M_PI*pow(t,.74))*(j%2==1?.55:1.);
                CGFloat u=dx,v=dy+lift*4*(1-2*t), length=MAX(hypot(u,v),.01);
                [leaf lineToPoint:NSMakePoint(dx*t-v*w/length,dy*t+4*lift*t*(1-t)+u*w/length)];
            }
        }
        [leaf closePath];[leaf fill];
    }
    [NSGraphicsContext restoreGraphicsState];
}
static void drawVI(NSRect rect,BOOL detail) {
    [NSGraphicsContext saveGraphicsState];
    NSAffineTransform *tr=[NSAffineTransform transform];
    [tr translateXBy:rect.origin.x yBy:rect.origin.y];
    [tr scaleXBy:rect.size.width/680. yBy:rect.size.height/500.]; [tr concat];
    NSBezierPath *logo=NSBezierPath.bezierPath;
    NSPoint left[]={{0,500},{159,500},{253,182},{346,500},{502,500},{331,0},{172,0}};
    NSPoint right[]={{535,500},{680,500},{680,0},{535,0}};
    poly(logo,left,7);poly(logo,right,4);
    if (detail) {
        NSAffineTransform *shift=[NSAffineTransform transform]; [shift translateXBy:0 yBy:-7];
        NSBezierPath *edge=[logo copy]; [edge transformUsingAffineTransform:shift]; [ink(0xa4487c,.6) setFill]; [edge fill];
    }
    [NSGraphicsContext saveGraphicsState];
    [logo addClip];
    CGFloat offsets[]={0,.24,.52,.76,1};
    NSGradient *sky=[[NSGradient alloc] initWithColors:@[ink(0x9853ec,1),ink(0xe24cad,1),ink(0xff676f,1),ink(0xffae6b,1),ink(0xffeab5,1)] atLocations:offsets colorSpace:NSColorSpace.sRGBColorSpace];
    [sky drawFromPoint:NSMakePoint(0,0) toPoint:NSMakePoint(0,500) options:0];
    if (detail) {
        // Rounded sun, reflected light and a shoreline inside the monogram.
        [ink(0xffdeb0,.85) setFill];
        [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(510,134,114,114)] fill];
        [ink(0x982e85,.5) setFill];NSRectFillUsingOperation(NSMakeRect(532,0,155,152),NSCompositingOperationSourceOver);
        for(int j=0;j<6;j++){
            CGFloat y=146-j*10;
            [ink(0xffac9a,.88-j*.115) setFill];
            NSRectFillUsingOperation(NSMakeRect(524+17*(j%2),y,83-j*8,4.5),NSCompositingOperationSourceOver);
        }
        [ink(0x572061,.53) setFill];palm(602,175,.59,5,.11);
        [ink(0x3f1b58,.86) setFill];palm(645,257,.99,7,.04);
        [ink(0x612778,.70) setFill];palm(242,140,.7,8,.41);
        [ink(0x572169,.55) setFill];palm(295,87,.52,-12,.31);
        [ink(0xfffaea,.49) setStroke];logo.lineWidth=8;[logo stroke];
    }
    [NSGraphicsContext restoreGraphicsState];
    [NSGraphicsContext restoreGraphicsState];
}
static void drawIcon(CGFloat n) {
    NSBezierPath *tile=[NSBezierPath bezierPathWithRoundedRect:NSMakeRect(99,99,826,826) xRadius:191 yRadius:191];
    [NSGraphicsContext saveGraphicsState];
    NSShadow *s=NSShadow.new; s.shadowOffset=NSMakeSize(0,-13*n/1024.);
    s.shadowBlurRadius=20*n/1024.;s.shadowColor=[NSColor colorWithWhite:0 alpha:.23];[s set];
    [ink(0x120e20,1) setFill];[tile fill];
    [NSGraphicsContext restoreGraphicsState];
    [NSGraphicsContext saveGraphicsState];[tile addClip];
    NSGradient *base=[[NSGradient alloc] initWithColors:@[ink(0x36304c,1),ink(0x20162e,1),ink(0x0c0d20,1)]];
    [base drawFromPoint:NSMakePoint(435,940) toPoint:NSMakePoint(512,98) options:NSGradientDrawsAfterEndingLocation|NSGradientDrawsBeforeStartingLocation];
    NSGradient *glint=[[NSGradient alloc] initWithStartingColor:ink(0x9d365f,.43) endingColor:ink(0xd23673,0)];
    [glint drawFromCenter:NSMakePoint(473,509) radius:1 toCenter:NSMakePoint(480,513) radius:485 options:0];
    if(n>=48) {
        [ink(0xffdbc4,.22) setStroke];tile.lineWidth=8;[tile stroke];
    }
    [NSGraphicsContext restoreGraphicsState];
    drawVI(n<48?NSMakeRect(156,250,712,524):NSMakeRect(166,267,682,501),n>=64);
}
