// Exercise a real AppKit drag session on the disposable Mac runner. No
// system-wide clicks, Accessibility request or interaction with other apps.
#import "../crates/link-input/native/drag.m"
#include <assert.h>
#include <unistd.h>

static int pressed, released, finished;
static int identity;
bool el_cancelled(void *ctx) { return false; }
void el_pressed(void *ctx) { assert(ctx==&identity); pressed++; }
void el_released(void *ctx, bool accepted) { assert(ctx==&identity); released++; }
bool el_write(void *ctx, size_t index, const char *path) { return false; }
void el_finish(void *ctx, int32_t result) { assert(ctx==&identity); finished++; }

int main(void) {
    @autoreleasepool {
        if (!getenv("GITHUB_ACTIONS")) return 0;
        prepare();
        alarm(12);
        const char *manifest="[{\"name\":\"Example.txt\",\"index\":0,\"folder\":false}]";
        el_start(&identity,(const uint8_t *)manifest,strlen(manifest),(uint8_t *)"",0);
        double limit=NSProcessInfo.processInfo.systemUptime + 2;
        do { el_pump(); } while (NSProcessInfo.processInfo.systemUptime < limit);
        ELSource *source=sessions.anyObject;
        fprintf(stderr,"AppKit session: pressed=%d started=%d began=%d ended=%d released=%d finished=%d\n",
            pressed,source.started,source.began,source.ended,released,finished);
        assert(pressed==1 && source.began && !source.ended && !released);
        NSPanel *win=source.starter;
        NSEvent *up = [NSEvent mouseEventWithType:NSEventTypeLeftMouseUp
            location:[win convertPointFromScreen:NSEvent.mouseLocation]
            modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
            windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1 pressure:0];
        [NSApp postEvent:up atStart:YES];
        limit=NSProcessInfo.processInfo.systemUptime+2;
        do { el_pump(); } while (!released && NSProcessInfo.processInfo.systemUptime < limit);
        fprintf(stderr,"AppKit release: released=%d finished=%d\n",released,finished);
        assert(released==1);
        alarm(0);
    }
    return 0;
}