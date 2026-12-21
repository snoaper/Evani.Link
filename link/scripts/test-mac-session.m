// Real AppKit source on a disposable Mac runner. Direct simulated events
// only to this application's queue. No Accessibility access or system clicks.
#import "../crates/link-input/native/drag.m"
#include <assert.h>
#include <unistd.h>

static int pressed, released, finished, ticks;
static bool began;
static int identity;
bool el_cancelled(void *ctx) { return false; }
void el_pressed(void *ctx) {
    assert(ctx==&identity);
    fprintf(stderr,"Mac drag accepted the offer.\n");
    pressed++;
}
void el_released(void *ctx, bool accepted) {
    assert(ctx==&identity);
    fprintf(stderr,"AppKit ended the drag, copy=%d\n",accepted);
    released++;
}
bool el_write(void *ctx, size_t index, const char *path) { return false; }
void el_finish(void *ctx, int32_t result) { assert(ctx==&identity); finished++; }

static void sendTestMouse(NSPanel *win, NSEventType type) {
    NSPoint pos = [win convertPointFromScreen:NSEvent.mouseLocation];
    pos.x += 8;
    pos.y -= 9;
    NSEvent *event = [NSEvent mouseEventWithType:type location:pos
        modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
        windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1
        pressure:type == NSEventTypeLeftMouseUp ? 0 : 1];
    [NSApp postEvent:event atStart:YES];
}

int main(void) {
    @autoreleasepool {
        if (!getenv("GITHUB_ACTIONS")) return 0;
        prepare();
        alarm(10);
        // AppKit may run a nested event-tracking loop in beginDraggingSession.
        // Keep the stimulus independent of when that method returns.
        NSTimer *test = [NSTimer timerWithTimeInterval:.1 repeats:YES block:^(NSTimer *timer) {
            ELSource *source = sessions.anyObject;
            if (!source || released) return;
            ticks++;
            if (source.began) began = true;
            if (ticks==1 || ticks==15 || ticks==25)
                fprintf(stderr,"Tick %d: started=%d began=%d ended=%d mode=%s\n",
                    ticks,source.started,source.began,source.ended,NSRunLoop.mainRunLoop.currentMode.UTF8String);
            if (source.starter && ticks<=18)
                sendTestMouse(source.starter,ticks<16 ? NSEventTypeLeftMouseDragged : NSEventTypeLeftMouseUp);
        }];
        [NSRunLoop.mainRunLoop addTimer:test forMode:NSRunLoopCommonModes];
        const char *manifest="[{\"name\":\"Example.txt\",\"index\":0,\"folder\":false}]";
        el_start(&identity,(const uint8_t *)manifest,strlen(manifest),(uint8_t *)"",0);
        double limit=NSProcessInfo.processInfo.systemUptime + 6;
        do { el_pump(); } while (!released && NSProcessInfo.processInfo.systemUptime < limit);
        [test invalidate];
        fprintf(stderr,"AppKit session: pressed=%d began=%d ticks=%d released=%d finished=%d\n",
            pressed,began,ticks,released,finished);
        assert(pressed==1 && began && ticks>=16 && released==1);
        alarm(0);
    }
    return 0;
}