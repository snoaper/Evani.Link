// Cursor ownership is independent of files and of which app has key focus.
// A session event tap can suppress a click even when WindowServer has already
// moved the cursor. Keep checking the actual cursor after the tap returns.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Carbon/Carbon.h>
#include <dlfcn.h>
#include <unistd.h>
#include <pthread.h>
#include <stdatomic.h>

extern void el_prepare_app(void);
extern NSPanel *el_input_panel(NSView *view, CGPoint p, CGFloat side);

typedef enum { ELLocal, ELIdle, ELHolding } ELMode;
static pthread_mutex_t cursorLock = PTHREAD_MUTEX_INITIALIZER;
static ELMode mode;
static CGPoint anchor;
static BOOL ownsHide;
static uint64_t generation;
static _Atomic uint64_t latestUI;
static dispatch_source_t guard;
static uint64_t repairs;

static unsigned int visibilityTick;

int el_cursor_visibility(void) {
    typedef boolean_t (*Visible)(void);
    static Visible query;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        query = (Visible)dlsym(RTLD_DEFAULT,"CGCursorIsVisible");
    });
    return query ? query() : -1;
}

static CGPoint livePoint(void) {
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return CGPointMake(NAN,NAN);
    CGPoint p = CGEventGetLocation(event);
    CFRelease(event);
    return p;
}

static BOOL samePoint(CGPoint a, CGPoint b) {
    return fabs(a.x-b.x) < .5 && fabs(a.y-b.y) < .5;
}

// Draw a genuinely transparent image. An NSImage with no representation
// can cause AppKit to substitute the arrow when it resets a cursor rect.
static NSCursor *blankCursor(void) {
    static NSCursor *blank;
    if (!blank) {
        NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
            pixelsWide:16 pixelsHigh:16 bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
            isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:64 bitsPerPixel:32];
        memset(bitmap.bitmapData,0,bitmap.bytesPerRow*bitmap.pixelsHigh);
        NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(16,16)];
        [image addRepresentation:bitmap];
        blank = [[NSCursor alloc] initWithImage:image hotSpot:NSZeroPoint];
    }
    return blank;
}

@interface ELHeldCursorView : NSView
@end
@implementation ELHeldCursorView
- (void)resetCursorRects {
    [self addCursorRect:self.bounds cursor:blankCursor()];
    [blankCursor() set];
}
- (void)cursorUpdate:(NSEvent *)event {
    (void)event;
    [blankCursor() set];
}
@end

// A nonactivating NSPanel cannot acquire ownership of the system cursor.
@interface ELCursorPanel : NSPanel
@end
@implementation ELCursorPanel
- (BOOL)canBecomeKeyWindow { return YES; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

static NSPanel *holdingPanel(CGPoint p) {
    CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
    NSRect frame = NSMakeRect(p.x-80, top-p.y-80, 160, 160);
    NSPanel *win = [[ELCursorPanel alloc] initWithContentRect:frame
        styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
    win.opaque = NO;
    win.releasedWhenClosed = NO;
    win.hidesOnDeactivate = NO;
    win.hasShadow = NO;
    win.backgroundColor = [NSColor colorWithWhite:0 alpha:.004];
    win.level = NSStatusWindowLevel;
    win.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                            NSWindowCollectionBehaviorFullScreenAuxiliary |
                            NSWindowCollectionBehaviorIgnoresCycle;
    win.contentView = [[ELHeldCursorView alloc] initWithFrame:NSMakeRect(0,0,160,160)];
    return win;
}

// macOS only guarantees disassociation and hiding for the frontmost
// application. Hold focus with the accessory agent while the physical
// pointer is on a different computer. Never activate the tray window.
static NSRunningApplication *previousApp;
static void hideOnce(void);
static void showOnce(void);
static BOOL canTakeFocus(NSRunningApplication *app) {
    return app && !app.terminated && !IsSecureEventInputEnabled() &&
        ![app.bundleIdentifier isEqualToString:@"com.apple.loginwindow"];
}

static void refreshHold(uint64_t stamp) {
    pthread_mutex_lock(&cursorLock);
    if (mode == ELHolding && generation == stamp) {
        CGAssociateMouseAndMouseCursorPosition(false);
        CGWarpMouseCursorPosition(anchor);
        if (el_cursor_visibility()==1) showOnce();
        hideOnce();
    }
    pthread_mutex_unlock(&cursorLock);
}

static void takeCursorFocus(NSPanel *panel, uint64_t stamp) {
    if (IsSecureEventInputEnabled()) return;
    if (NSApp.active) {
        [panel makeKeyAndOrderFront:nil];
        refreshHold(stamp);
        return;
    }
    NSRunningApplication *active = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (!canTakeFocus(active)) return;
    previousApp = active;
    [panel orderFrontRegardless];
    [NSApp activate];
    [panel makeKeyAndOrderFront:nil];
    // On Sonoma and later the cooperative request can leave Finder
    // frontmost, with a successful hide call but a visible system cursor.
    // Ask explicitly only for this one user-initiated crossing, and only
    // if the same app is still frontmost. Never repeatedly take focus.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,40*NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        if (stamp != atomic_load(&latestUI)) return;
        NSRunningApplication *now = NSWorkspace.sharedWorkspace.frontmostApplication;
        if (!NSApp.active && canTakeFocus(now) &&
            now.processIdentifier == active.processIdentifier &&
            el_cursor_visibility() != 0) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
        }
        if (stamp == atomic_load(&latestUI)) refreshHold(stamp);
    });
    // Activation is asynchronous. Once AppKit has finished, detach again
    // under the same ownership check, even when macOS reports a hidden
    // cursor but had declined the first association request.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,120*NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        if (NSApp.active && stamp == atomic_load(&latestUI)) refreshHold(stamp);
    });
}

static void restoreCursorFocus(void) {
    NSRunningApplication *prior = previousApp;
    previousApp = nil;
    if (!prior || prior.terminated) return;
    NSRunningApplication *current = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (current.processIdentifier != getpid() || IsSecureEventInputEnabled()) return;
    // Do not override a manual switch or reopen an app that has quit.
    [NSApp yieldActivationToApplication:prior];
    [prior activateWithOptions:0];
}

// AppKit only on the main queue. A late hide must not land after a return.
static void updateSurface(void) {
    const uint64_t stamp = generation;
    atomic_store(&latestUI,stamp);
    const ELMode state = mode;
    const CGPoint p = anchor;
    dispatch_async(dispatch_get_main_queue(), ^{
        static NSPanel *panel;
        if (stamp != atomic_load(&latestUI)) return;
        BOOL hadPanel = panel != nil;
        [panel orderOut:nil];
        panel = nil;
        if (state != ELHolding) restoreCursorFocus();
        if (state == ELLocal) {
            if (hadPanel) [NSCursor.arrowCursor set];
            return;
        }
        el_prepare_app();
        if (stamp != atomic_load(&latestUI)) return;
        // A little travel inside this surface is still invisible if another
        // program temporarily resumes cursor association on a display change.
        if (state == ELHolding) {
            panel = holdingPanel(p);
            if (stamp == atomic_load(&latestUI)) takeCursorFocus(panel,stamp);
        } else {
            panel = el_input_panel([ELHeldCursorView new],p,10);
        }
        [panel invalidateCursorRectsForView:panel.contentView];
        [panel.contentView resetCursorRects];
    });
}

static void hideOnce(void) {
    if (!ownsHide) ownsHide = CGDisplayHideCursor(CGMainDisplayID()) == kCGErrorSuccess;
}

static void showOnce(void) {
    if (ownsHide && CGDisplayShowCursor(CGMainDisplayID()) == kCGErrorSuccess) ownsHide = NO;
}

// The timer, release warp and end of grab all take this lock. No pointer
// correction may run after a handback, even if an old tick was queued.
static void repairCursor(uint64_t stamp) {
    pthread_mutex_lock(&cursorLock);
    if (stamp == generation && mode == ELHolding) {
        CGPoint actual = livePoint();
        const BOOL moved = isfinite(actual.x) && isfinite(actual.y) && !samePoint(actual,anchor);
        if (moved) {
            repairs++;
            CGAssociateMouseAndMouseCursorPosition(false);
            CGWarpMouseCursorPosition(anchor);
        }
        // An app, a display switch or WindowServer may restore the arrow
        // independently of the position. Reassert only a missing hide, and
        // never increase our reference count beyond one.
        if (++visibilityTick >= 12) {
            visibilityTick = 0;
            if (el_cursor_visibility() == 1) {
                showOnce();
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (stamp == atomic_load(&latestUI)) [blankCursor() set];
                });
            }
            hideOnce();
        }
    }
    pthread_mutex_unlock(&cursorLock);
}

static void stopGuard(void) {
    if (guard) {
        dispatch_source_cancel(guard);
        guard = nil;
    }
}

void el_cursor_hold(int32_t x, int32_t y) {
    pthread_mutex_lock(&cursorLock);
    const uint64_t stamp = ++generation;
    stopGuard();
    mode = ELHolding;
    anchor = CGPointMake(x,y);
    repairs = 0;
    visibilityTick = 0;
    hideOnce();
    // Disassociate before moving the old cursor. This can be refused for a
    // background process, so the event filter and guard stand on their own.
    CGAssociateMouseAndMouseCursorPosition(false);
    CGWarpMouseCursorPosition(anchor);
    updateSurface();
    guard = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER,0,0,
                                    dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE,0));
    dispatch_source_set_timer(guard,dispatch_time(DISPATCH_TIME_NOW,0),
                              5*NSEC_PER_MSEC,500*NSEC_PER_USEC);
    dispatch_source_set_event_handler(guard, ^{ repairCursor(stamp); });
    dispatch_resume(guard);
    pthread_mutex_unlock(&cursorLock);
}

void el_cursor_return(bool land, int32_t x, int32_t y) {
    pthread_mutex_lock(&cursorLock);
    ++generation;
    stopGuard();
    const BOOL wasHeld = mode == ELHolding;
    mode = ELLocal;
    if (wasHeld) CGAssociateMouseAndMouseCursorPosition(true);
    if (land && wasHeld) {
        CGWarpMouseCursorPosition(CGPointMake(x,y));
        CGAssociateMouseAndMouseCursorPosition(true);
    }
    showOnce();
    updateSurface();
    pthread_mutex_unlock(&cursorLock);
}

// The old receiver hides until its own mouse moves. Unlike the sending
// Mac, it must stay attached and may never start the position guard.
void el_park(bool idle) {
    pthread_mutex_lock(&cursorLock);
    if (mode != ELHolding && idle != (mode == ELIdle)) {
        ++generation;
        mode = idle ? ELIdle : ELLocal;
        if (idle) {
            anchor = livePoint();
            if (!isfinite(anchor.x) || !isfinite(anchor.y)) anchor = CGPointZero;
            hideOnce();
        } else {
            showOnce();
        }
        updateSurface();
    }
    pthread_mutex_unlock(&cursorLock);
}

// Injection and ordinary warps cannot attach a mouse owned by another PC.
void el_pointer_warp(int32_t x, int32_t y) {
    pthread_mutex_lock(&cursorLock);
    if (mode != ELHolding) {
        CGWarpMouseCursorPosition(CGPointMake(x,y));
        CGAssociateMouseAndMouseCursorPosition(true);
    }
    pthread_mutex_unlock(&cursorLock);
}
