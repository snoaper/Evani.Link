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

// Read the actual system cursor image in the disposable test desktop.
// An invisible, fully transparent cursor can still be counted as shown by
// Quartz. An unavailable image is never considered a passing observation.
static int opaquePixels(void) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    NSCursor *cursor = [NSCursor currentSystemCursor];
#pragma clang diagnostic pop
    if (!cursor || !cursor.image.isValid) return -1;
    NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:cursor.image.TIFFRepresentation];
    if (!rep || !rep.hasAlpha || rep.pixelsWide<1 || rep.pixelsHigh<1) return -1;
    int count = 0;
    for (NSInteger y=0;y<rep.pixelsHigh;y++) for (NSInteger x=0;x<rep.pixelsWide;x++) {
        if ([rep colorAtX:x y:y].alphaComponent>0) count++;
    }
    return count;
}

static void describe(const char *point) {
    pthread_mutex_lock(&cursorLock);
    BOOL own=ownsHide;
    pthread_mutex_unlock(&cursorLock);
    fprintf(stderr,"%s: active=%d visibility=%d owned=%d nontransparent=%d foreground=%d\n",
        point,NSApp.active,el_cursor_visibility(),own,opaquePixels(),
        NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier==getpid());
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
        describe("Before");
        NSRunningApplication *prior = NSWorkspace.sharedWorkspace.frontmostApplication;
        el_cursor_hold(pin.x,pin.y);
        pumpFor(.35);
        fprintf(stderr,"Hold: active=%d visibility=%d initial=%d pin=%d\n",
            NSApp.active,el_cursor_visibility(),start,samePoint(pin,livePoint()));
        assert(samePoint(pin,livePoint()));
        assert(blankCursor().image.isValid);
        describe("Held");
        assert(el_cursor_visibility()==0);
        assert(opaquePixels()<=0);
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
        describe("Moved");
        assert(el_cursor_visibility()==0);
        // A visibility reset while position stays fixed must be repaired too.
        if (start==1) {
            pthread_mutex_lock(&cursorLock);
            showOnce();
            pthread_mutex_unlock(&cursorLock);
            pumpFor(.2);
            describe("Reasserted");
            assert(el_cursor_visibility()==0);
        }
        el_cursor_return(true,back.x,back.y);
        repairCursor(original);
        pumpFor(.15);
        assert(samePoint(back,livePoint()));
        assert(!ownsHide && !guard && mode==ELLocal);
        describe("Returned");
        assert(el_cursor_visibility()==start);
        if (prior && !prior.terminated) {
            pumpFor(.2);
            fprintf(stderr,"Restored previous app: %d\n",prior.active);
            assert(prior.active);
        }
        // The user returned before a queued activation/association retry.
        // Old callbacks must not reactivate Link, re-hide or re-pin.
        el_cursor_hold(pin.x,pin.y);
        pumpFor(.01);
        el_cursor_return(true,back.x,back.y);
        pumpFor(.32);
        assert(samePoint(back,livePoint()));
        assert(el_cursor_visibility()==start);
        if (prior && !prior.terminated) assert(prior.active);
        for (int n=0;n<8;n++) {
            el_cursor_hold(pin.x,pin.y);
            el_cursor_hold(pin.x,pin.y);
            el_cursor_return(false,0,0);
        }
        // Exercise both physical sides, including differing heights and
        // re-crossings faster than the delayed foreground retry.
        for (int n=0;n<10;n++) {
            CGPoint at = CGPointMake(n%2 ? CGRectGetMinX(screen)+16 :
                CGRectGetMaxX(screen)-17, floor(CGRectGetHeight(screen)*(1+(n/2)*4)/20));
            CGPoint aligned = CGPointMake(pin.x,at.y);
            el_pointer_warp(at.x,at.y);
            el_cursor_hold(aligned.x,aligned.y);
            pumpFor(.07);
            assert(samePoint(aligned,livePoint()));
            el_cursor_return(true,at.x,at.y);
            pumpFor(.16);
            assert(samePoint(at,livePoint()));
            assert(!ownsHide && !guard && mode==ELLocal);
            el_pointer_warp(pin.x,pin.y);
            el_pointer_warp(at.x,at.y);
            pumpFor(.03);
            assert(samePoint(at,livePoint()));
        }
        puts("Both Mac edges preserved all ten landing and handback rows.");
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
