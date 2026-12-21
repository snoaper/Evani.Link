// WindowServer check on a disposable hosted Mac only. Never install an
// event tap, change permissions, or send clicks or keyboard input here.
#import "../crates/link-input/native/pointer.m"
#include <assert.h>
#include <unistd.h>
extern bool el_pump(void);

static void pumpFor(double seconds) {
    double end = NSProcessInfo.processInfo.systemUptime + seconds;
    do { el_pump(); } while (NSProcessInfo.processInfo.systemUptime<end);
}

int main(void) {
    @autoreleasepool {
        if (!getenv("GITHUB_ACTIONS") || !getenv("RUNNER_ENVIRONMENT") ||
            strcmp(getenv("RUNNER_ENVIRONMENT"),"github-hosted")) return 0;
        alarm(20);
        el_prepare_app();
        pumpFor(.1);
        CGPoint saved = livePoint();
        CGRect screen = CGDisplayBounds(CGMainDisplayID());
        CGPoint pin = CGPointMake(floor(CGRectGetMidX(screen)),floor(CGRectGetMidY(screen)));
        CGPoint back = CGPointMake(CGRectGetMaxX(screen)-17,pin.y);
        int start = el_cursor_visibility();
        NSRunningApplication *prior = NSWorkspace.sharedWorkspace.frontmostApplication;
        el_cursor_hold(pin.x,pin.y);
        pumpFor(.35);
        fprintf(stderr,"Hold: active=%d visibility=%d initial=%d pin=%d\n",
            NSApp.active,el_cursor_visibility(),start,samePoint(pin,livePoint()));
        assert(samePoint(pin,livePoint()));
        assert(blankCursor().image.isValid);
        assert(el_cursor_visibility()!=1);
        uint64_t original = generation;
        for (int n=0;n<12;n++) {
            // Simulate a background app losing disassociation. The pointer
            // moves *after* capture, including just one final leftward move.
            CGAssociateMouseAndMouseCursorPosition(true);
            CGPoint moved = CGPointMake(pin.x-30-10*n,pin.y+n);
            assert(CGWarpMouseCursorPosition(moved)==kCGErrorSuccess);
            pumpFor(.06);
            assert(samePoint(pin,livePoint()));
        }
        pthread_mutex_lock(&cursorLock);
        uint64_t count=repairs;
        pthread_mutex_unlock(&cursorLock);
        fprintf(stderr,"Repaired %llu forced slips, visibility=%d\n",(unsigned long long)count,el_cursor_visibility());
        assert(count>=12);
        assert(el_cursor_visibility()!=1);
        // A visibility reset while position stays fixed must be repaired too.
        if (start==1) {
            pthread_mutex_lock(&cursorLock);
            showOnce();
            pthread_mutex_unlock(&cursorLock);
            pumpFor(.2);
            assert(el_cursor_visibility()==0);
        }
        el_cursor_return(true,back.x,back.y);
        repairCursor(original);
        pumpFor(.15);
        assert(samePoint(back,livePoint()));
        assert(!ownsHide && !guard && mode==ELLocal);
        assert(el_cursor_visibility()==start);
        if (prior && !prior.terminated) {
            pumpFor(.2);
            fprintf(stderr,"Restored previous app: %d\n",prior.active);
            assert(prior.active);
        }
        for (int n=0;n<8;n++) {
            el_cursor_hold(pin.x,pin.y);
            el_cursor_hold(pin.x,pin.y);
            el_cursor_return(false,0,0);
        }
        el_park(true);
        assert(!guard && mode==ELIdle);
        el_park(false);
        el_pointer_warp(saved.x,saved.y);
        pumpFor(.14);
        assert(!guard && mode==ELLocal && !ownsHide);
        assert(el_cursor_visibility()==start);
        assert(samePoint(saved,livePoint()));
        puts("Cursor guard passed leftward drift, release, ownership changes and stale timers.");
        alarm(0);
    }
    return 0;
}
