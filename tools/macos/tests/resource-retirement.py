"""Exercise the Metal bridge's actual retirement queue with synthetic Objective-C readers."""

import subprocess
import tempfile
from pathlib import Path

source = Path(__file__).resolve().parents[1] / 'metal-bridge.sh'
s = source.read_text()
def section(a,b):
    i=s.index(a); j=s.index(b,i)
    return s[i:j]
test=r'''#import <Foundation/Foundation.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <assert.h>
typedef uint64_t u64;
typedef int NTSTATUS;
@interface FakeEvent : NSObject
@property u64 signaledValue;
@end
@implementation FakeEvent
@end
static FakeEvent *event;
static _Atomic int live;
@interface LifetimeProbe : NSObject
@property NSInteger number;
@end
@implementation LifetimeProbe
-(id)init {
    if ((self=[super init])) atomic_fetch_add(&live,1);
    return self;
}
-(void)dealloc { atomic_fetch_sub(&live,1); }
@end
static NTSTATUS release_now(void *raw) {
    id object=(__bridge_transfer id)raw;
    assert([object isKindOfClass:NSArray.class] && [object count]==1 && [object[0] isKindOfClass:LifetimeProbe.class]);
    return 0;
}
'''
test+=section('static _Atomic u64 last_serial;','// VICTORY_METAL_ERROR_DETAIL')
test+=section('static NSMutableArray *held_objects;', 'static NTSTATUS release_now(void *raw);')
test+='static _Atomic int retired_any;\n'
test+=section('static void release_held_in_pool(void)\n{','// An object of the bridge')
test+=section('static void retire(id object)\n{','// A scratch buffer grows')
test+=r'''
static void drain(u64 done) {
    event.signaledValue=done;
    @autoreleasepool { release_held_in_pool(); }
}
int main(void) {
    @autoreleasepool {
        event=[FakeEvent new];
        retire(nil);
        assert(held_count()==0);
        last_serial=7;
        @autoreleasepool { retire([LifetimeProbe new]); }
        assert(live==1 && held_count()==1);
        drain(7); assert(live==1);
        ++last_serial;
        @autoreleasepool { retire([LifetimeProbe new]); }
        drain(8); assert(live==1 && held_count()==1);
        drain(9); assert(live==0 && held_count()==0);
        // A separately retained display reader can outlive the title serial.
        __attribute__((objc_precise_lifetime)) LifetimeProbe *reader=[LifetimeProbe new];
        @autoreleasepool { retire(reader); }
        drain(9); assert(live==1 && held_count()==0);
        reader=nil;
        assert(live==0);
        last_serial=9;
        for (int f=0;f<5000;f++) {
            @autoreleasepool { retire([LifetimeProbe new]); retire([LifetimeProbe new]); }
            ++last_serial;
            drain(last_serial-4);
            assert(live<=8 && held_count()<=8);
        }
        drain(last_serial);
        assert(live==0 && held_count()==0);
        dispatch_apply(4, dispatch_get_global_queue(QOS_CLASS_UTILITY,0), ^(size_t i){
            for (int n=0;n<250;n++) {
                if (i==0) ++last_serial;
                @autoreleasepool { retire([LifetimeProbe new]); }
            }
        });
        assert(held_count()==1000 && live==1000);
        u64 prev=0;
        for(NSNumber *n in held_serials) { assert(n.unsignedLongLongValue>=prev); prev=n.unsignedLongLongValue; }
        drain(last_serial+1);
        assert(held_count()==0 && live==0);
        puts("PASS next serial, additional reader, 10,000 replacements, 1,000 concurrent retirements, ordered drain, zero live at end");
    }
    return 0;
}
'''
with tempfile.TemporaryDirectory() as root:
    source = Path(root) / 'test.m'
    binary = Path(root) / 'test'
    source.write_text(test)
    subprocess.run(['xcrun', 'clang', '-std=gnu11', '-fobjc-arc', '-fblocks', '-O2', '-framework', 'Foundation',
                    str(source), '-o', str(binary)], check=True)
    subprocess.run([str(binary)], check=True)
