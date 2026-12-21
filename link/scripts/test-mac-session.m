// Real AppKit panels and a worker-thread release, with no global mouse
// events. Resolving a destination never writes to the runner's desktop.
#import "../crates/link-input/native/drag.m"
#import "../crates/link-input/native/browser.m"
#include <assert.h>

static void checkSession(const char *sample) {
    void *site = el_site_badge("example.org");
    assert(site != NULL);
    dispatch_sync(dispatch_get_main_queue(), ^{
        ELDragPreview *v = (__bridge ELDragPreview *)site;
        assert(v.badge.visible && v.badge.ignoresMouseEvents && v.timer.valid);
        assert(!v.target && !v.badge.keyWindow);
        NSRect screen = NSScreen.screens.firstObject.visibleFrame;
        NSPoint left = NSMakePoint(NSMinX(screen)+2,NSMidY(screen));
        NSPoint right = NSMakePoint(NSMaxX(screen)-2,NSMidY(screen));
        [v moveTo:left];
        assert(NSMinX(v.badge.frame)>left.x);
        [v moveTo:right];
        assert(NSMaxX(v.badge.frame)<right.x);
        assert(NSContainsRect(screen,v.badge.frame));
    });
    el_close_site_badge(site);
    puts("Website badge followed both edges without taking focus or capturing clicks.");
    uint8_t bytes[262144];
    size_t n = el_icon(sample,bytes,sizeof(bytes));
    assert(n > 0);
    void *handle = el_preview(bytes,n,"Holiday.png",1,false);
    assert(handle != NULL);
    __block NSPoint release;
    dispatch_sync(dispatch_get_main_queue(), ^{
        ELDragPreview *v = (__bridge ELDragPreview *)handle;
        assert(v.badge.visible && v.target.visible);
        assert(v.badge.ignoresMouseEvents && v.target.ignoresMouseEvents);
        assert(v.thumbnail.image.isValid && v.thumbnail.image.size.width==96);
        NSRect screen = NSScreen.screens.firstObject.visibleFrame;
        NSPoint p = NSMakePoint(NSMidX(screen),NSMidY(screen));
        [v moveTo:p];
        NSPoint before = v.badge.frame.origin;
        [v moveTo:NSMakePoint(p.x-100,p.y+50)];
        assert(!NSEqualPoints(before,v.badge.frame.origin));
    });
    // The old Mac receiver timed out after one second while held.
    [NSThread sleepForTimeInterval:1.35];
    dispatch_sync(dispatch_get_main_queue(), ^{
        ELDragPreview *v = (__bridge ELDragPreview *)handle;
        assert(v.badge.visible && v.target.visible && v.timer.valid);
        NSPoint p = NSMakePoint(NSMidX(v.destination),NSMidY(v.destination));
        [v moveTo:p];
        assert(v.hovered);
        release = NSMakePoint(p.x,NSMaxY(NSScreen.screens.firstObject.frame)-p.y);
    });
    char path[4096] = {};
    assert(el_finish_preview(handle,true,release.x,release.y,path,sizeof(path))==1);
    assert(strcmp(path,desktopFolder().fileSystemRepresentation)==0);
    __block NSPoint clear;
    dispatch_sync(dispatch_get_main_queue(), ^{
        NSRect screen = NSScreen.screens.firstObject.frame;
        clear = NSMakePoint(NSMaxX(screen)*.28,NSMaxY(screen)*.65);
    });
    void *bare = el_preview(bytes,n,"Bare.png",1,false);
    assert(bare != NULL);
    path[0] = 0;
    assert(el_finish_preview(bare,true,clear.x,clear.y,path,sizeof(path))==1);
    assert(strcmp(path,desktopFolder().fileSystemRepresentation)==0);
    void *outside = el_preview(bytes,n,"Outside.png",1,false);
    assert(outside != NULL);
    path[0] = 0;
    assert(el_finish_preview(outside,true,-1000000,-1000000,path,sizeof(path))==0);
    assert(path[0]==0);
    void *cancel = el_preview((const uint8_t *)"",0,"Two",2,true);
    assert(cancel != NULL);
    path[0] = 0;
    assert(el_finish_preview(cancel,false,release.x,release.y,path,sizeof(path))==0);
    assert(path[0]==0);
    assert(!usableFolder(@"https://example.org/a"));
    assert(!usableFolder(@"file://other-computer/path"));
    assert(usableFolder([NSURL fileURLWithPath:NSTemporaryDirectory()]));
    assert(!usableFolder([NSURL fileURLWithFileSystemRepresentation:sample isDirectory:NO relativeToURL:nil]));
    puts("Mac thumbnail displayed, moved, survived hold, resolved Desktop and cancelled cleanly.");
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (!getenv("GITHUB_ACTIONS")) return 0;
        assert(argc==2 || argc==3);
        if (argc==3) {
            assert(getenv("RUNNER_ENVIRONMENT") && !strcmp(getenv("RUNNER_ENVIRONMENT"),"github-hosted"));
            assert(!strncmp(argv[2],"http://127.0.0.1:",strlen("http://127.0.0.1:")));
        }
        prepare();
        alarm(36);
        dispatch_semaphore_t done=dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            @autoreleasepool {
                checkSession(argv[1]);
                if (argc==3) assert(el_open_website(argv[2]));
            }
            dispatch_semaphore_signal(done);
        });
        while (dispatch_semaphore_wait(done,DISPATCH_TIME_NOW)) el_pump();
        alarm(0);
    }
    return 0;
}
