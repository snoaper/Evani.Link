// AppKit belongs to the agent's main thread. All file bytes stay on the
// existing paired stream and are requested only after a real Finder drop.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

NS_ASSUME_NONNULL_BEGIN

extern bool el_cancelled(void *);
extern void el_pressed(void *);
extern void el_released(void *, bool);
extern bool el_write(void *, size_t, const char *);
extern void el_finish(void *, int32_t);

static void prepare(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
    });
}

bool el_pump(void) {
    if (!NSThread.isMainThread || !NSApp) return false;
    @autoreleasepool {
        NSEvent *event = [NSApp nextEventMatchingMask:NSEventMaskAny
            untilDate:[NSDate dateWithTimeIntervalSinceNow:.04]
            inMode:NSDefaultRunLoopMode dequeue:YES];
        if (event) [NSApp sendEvent:event];
        [NSApp updateWindows];
    }
    return true;
}

static void post(CGEventRef event) {
    if (!event) return;
    CGEventSetIntegerValueField(event, kCGEventSourceUserData, 0x45764C6B);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
}
static void escapeDrag(void) {
    post(CGEventCreateKeyboardEvent(NULL, 53, true));
    post(CGEventCreateKeyboardEvent(NULL, 53, false));
}
static CGPoint currentPoint(void) {
    CGEventRef e = CGEventCreate(NULL);
    if (!e) return CGPointZero;
    CGPoint p = CGEventGetLocation(e);
    CFRelease(e);
    return p;
}
bool el_button(uint32_t number) {
    return CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, number);
}

static NSPanel *panel(NSView *view, CGPoint p, CGFloat side) {
    CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
    NSRect frame = NSMakeRect(p.x-side/2, top-p.y-side/2, side, side);
    NSPanel *window = [[NSPanel alloc] initWithContentRect:frame
        styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
        backing:NSBackingStoreBuffered defer:NO];
    window.releasedWhenClosed = NO;
    window.hidesOnDeactivate = NO;
    window.opaque = NO;
    window.backgroundColor = [NSColor colorWithWhite:0 alpha:0.01];
    window.hasShadow = NO;
    window.level = NSStatusWindowLevel;
    window.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                                 NSWindowCollectionBehaviorFullScreenAuxiliary;
    view.frame = NSMakeRect(0,0,side,side);
    window.contentView = view;
    [window orderFrontRegardless];
    return window;
}

// A background process may not own the active app's cursor. A tiny
// nonactivating surface gives the parked pointer an empty cursor rect,
// instead of leaving it on the app's resize handle.
@interface ELParkView : NSView
@end
@implementation ELParkView
- (void)resetCursorRects {
    NSImage *blank = [[NSImage alloc] initWithSize:NSMakeSize(16,16)];
    NSCursor *cursor = [[NSCursor alloc] initWithImage:blank hotSpot:NSZeroPoint];
    [self addCursorRect:self.bounds cursor:cursor];
    [cursor set];
}
@end
void el_park(bool hide) {
    dispatch_async(dispatch_get_main_queue(), ^{
        static NSPanel *park;
        if (!hide) {
            if (park) {
                [park orderOut:nil];
                park = nil;
                [NSCursor.arrowCursor set];
            }
            return;
        }
        prepare();
        [park orderOut:nil];
        park = panel([ELParkView new],currentPoint(),10);
        [park invalidateCursorRectsForView:park.contentView];
        [park.contentView resetCursorRects];
    });
}

// Never consult the general clipboard or a previous drag. Read only the
// draggingInfo of a live operation that actually entered the catcher.
static id _Nullable el_read_drag(NSPasteboard *board) {
    NSMutableArray *files = [NSMutableArray array];
    NSString *site = nil;
    for (NSURL *url in [board readObjectsForClasses:@[NSURL.class] options:@{}]) {
        if (url.fileURL && url.path.isAbsolutePath) [files addObject:url.path];
        else if ([url.scheme.lowercaseString isEqual:@"https"] || [url.scheme.lowercaseString isEqual:@"http"])
            site = url.absoluteString;
    }
    return files.count ? (id)files : site;
}

@interface ELCatchView : NSView <NSDraggingDestination>
@property(nonatomic,strong) dispatch_semaphore_t ready;
@property(nonatomic,strong, nullable) NSData *payload;
@property(nonatomic) BOOL closed;
@end
@implementation ELCatchView
- (NSDragOperation)draggingEntered:(id<NSDraggingInfo>)sender {
    if (_closed || _payload || !el_button(0)) return NSDragOperationNone;
    NSPasteboard *board = sender.draggingPasteboard;
    id item = el_read_drag(board);
    if (item) {
        _payload = [NSJSONSerialization dataWithJSONObject:item options:NSJSONWritingFragmentsAllowed error:nil];
        if (_payload) {
            escapeDrag();
            post(CGEventCreateMouseEvent(NULL,kCGEventLeftMouseUp,currentPoint(),kCGMouseButtonLeft));
            dispatch_semaphore_signal(_ready);
        }
    }
    return NSDragOperationNone;
}
@end

size_t el_catch(int32_t x, int32_t y, uint32_t wait, uint8_t *dst, size_t cap) {
    @autoreleasepool {
        __block ELCatchView *view;
        __block NSPanel *window;
        dispatch_sync(dispatch_get_main_queue(), ^{
            if (!el_button(0)) return;
            prepare();
            view = [ELCatchView new];
            view.ready = dispatch_semaphore_create(0);
            [view registerForDraggedTypes:@[NSPasteboardTypeFileURL,NSPasteboardTypeURL]];
            window = panel(view,CGPointMake(x,y),100);
            // Give Finder another drag update even when the pointer is clamped.
            post(CGEventCreateMouseEvent(NULL,kCGEventLeftMouseDragged,currentPoint(),kCGMouseButtonLeft));
        });
        if (!view) return 0;
        dispatch_semaphore_wait(view.ready,dispatch_time(DISPATCH_TIME_NOW,(int64_t)wait*NSEC_PER_MSEC));
        __block NSData *data;
        dispatch_sync(dispatch_get_main_queue(), ^{
            view.closed = YES;
            data = view.payload;
            [view unregisterDraggedTypes];
            [window orderOut:nil];
            window.contentView = nil;
            window = nil;
            view = nil;
        });
        if (data.length && data.length <= cap) memcpy(dst,data.bytes,data.length);
        return data.length;
    }
}

// Use an orientation-correct 96 point preview for image files. Other items
// carry their Finder icon. Never decode a full-size image for a drag.
size_t el_icon(const char *path, uint8_t *dst, size_t cap) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
        CGImageSourceRef src = CGImageSourceCreateWithURL((__bridge CFURLRef)url,NULL);
        CGImageRef thumb = NULL;
        if (src) {
            NSDictionary *opts = @{(__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways:@YES,
                (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform:@YES,
                (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize:@96};
            thumb = CGImageSourceCreateThumbnailAtIndex(src,0,(__bridge CFDictionaryRef)opts);
            CFRelease(src);
        }
        __block NSData *png;
        dispatch_sync(dispatch_get_main_queue(), ^{
            prepare();
            NSImage *img = thumb ? [[NSImage alloc] initWithCGImage:thumb size:NSZeroSize] :
                                   [NSWorkspace.sharedWorkspace iconForFile:url.path];
            NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
                pixelsWide:96 pixelsHigh:96 bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
                isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
            [NSGraphicsContext saveGraphicsState];
            NSGraphicsContext.currentContext = [NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
            CGFloat scale = 96 / MAX(1, MAX(img.size.width,img.size.height));
            CGFloat w = img.size.width*scale, h = img.size.height*scale;
            [img drawInRect:NSMakeRect((96-w)/2,(96-h)/2,w,h)];
            [NSGraphicsContext restoreGraphicsState];
            png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        });
        if (thumb) CGImageRelease(thumb);
        if (!png.length || png.length > cap) return 0;
        memcpy(dst,png.bytes,png.length);
        return png.length;
    }
}

// Finder may request promises after the drag session ends. Each asynchronous
// write retains this source. Only its final release gives the Rust box back.
@interface ELSource : NSView <NSDraggingSource,NSFilePromiseProviderDelegate>
@property(nonatomic) void *ctx;
@property(nonatomic,strong, nullable) NSPanel *starter;
@property(nonatomic,strong) NSArray *roots;
@property(nonatomic,strong, nullable) NSImage *image;
@property(nonatomic,strong) NSOperationQueue *queue;
@property(nonatomic,strong, nullable) NSTimer *watch;
@property(nonatomic) BOOL started, ended, accepted, failed;
@property(nonatomic) BOOL began;
@property(nonatomic) NSUInteger completed;
@property(nonatomic) NSTimeInterval deadline;
@end
static NSMutableSet<ELSource *> *sessions;
@implementation ELSource
- (void)dealloc {
    if (_ctx) el_finish(_ctx, _failed ? -1 : (_accepted && _completed == _roots.count ? 1 : 0));
}
- (void)draggingSession:(NSDraggingSession *)session willBeginAtPoint:(NSPoint)point {
    _began = YES;
}
- (NSDragOperation)draggingSession:(NSDraggingSession *)s sourceOperationMaskForDraggingContext:(NSDraggingContext)c {
    return el_cancelled(_ctx) ? NSDragOperationNone : NSDragOperationCopy;
}
- (BOOL)ignoreModifierKeysForDraggingSession:(NSDraggingSession *)session { return YES; }
- (NSString *)filePromiseProvider:(NSFilePromiseProvider *)provider fileNameForType:(NSString *)type {
    return provider.userInfo[@"name"];
}
- (NSOperationQueue *)operationQueueForFilePromiseProvider:(NSFilePromiseProvider *)provider {
    return _queue;
}
- (void)filePromiseProvider:(NSFilePromiseProvider *)provider writePromiseToURL:(NSURL *)url
          completionHandler:(void (^)(NSError * _Nullable))completion {
    NSUInteger index = [provider.userInfo[@"index"] unsignedIntegerValue];
    BOOL ok = url.fileURL && el_write(_ctx,index,url.fileSystemRepresentation);
    completion(ok ? nil : [NSError errorWithDomain:NSCocoaErrorDomain code:NSFileWriteUnknownError userInfo:nil]);
    dispatch_async(dispatch_get_main_queue(), ^{
        self.failed |= !ok;
        self.completed++;
        if (self.ended && self.completed >= self.roots.count) [self closeSession];
    });
}
- (void)closeSession {
    [_watch invalidate];
    _watch = nil;
    [_starter orderOut:nil];
    _starter.contentView = nil;
    _starter = nil;
    [sessions removeObject:self];
}
- (void)draggingSession:(NSDraggingSession *)session endedAtPoint:(NSPoint)pt operation:(NSDragOperation)op {
    if (_ended) return;
    _ended = YES;
    _accepted = (op & NSDragOperationCopy) != 0 && !el_cancelled(_ctx);
    el_released(_ctx,_accepted);
    _deadline = NSProcessInfo.processInfo.systemUptime + 90;
    if (!_accepted || _completed >= _roots.count) [self closeSession];
}
- (void)beginAtCursor {
    if (_started || _ended || el_cancelled(_ctx)) { [self closeSession]; return; }
    // A PC press never took place in this window. Build the AppKit event
    // directly in its coordinate system. Never aim a system click at the
    // moving pointer or depend on a transparent window winning hit testing.
    NSPoint location = [_starter convertPointFromScreen:NSEvent.mouseLocation];
    NSEvent *event = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown
        location:location modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
        windowNumber:_starter.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
    if (!event) { _failed = YES; [self closeSession]; return; }
    NSMutableArray *items = [NSMutableArray array];
    for (NSDictionary *row in _roots) {
        NSString *ext = [row[@"name"] pathExtension];
        UTType *type = [row[@"folder"] boolValue] ? UTTypeFolder :
                        (ext.length ? [UTType typeWithFilenameExtension:ext] : nil);
        NSFilePromiseProvider *provider = [[NSFilePromiseProvider alloc]
            initWithFileType:(type ?: UTTypeData).identifier delegate:self];
        provider.userInfo = row;
        NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:provider];
        NSImage *image = _image ?: [NSWorkspace.sharedWorkspace iconForContentType:type ?: UTTypeData];
        [item setDraggingFrame:NSMakeRect(event.locationInWindow.x-32,event.locationInWindow.y-32,64,64) contents:image];
        [items addObject:item];
    }
    _started = YES;
    el_pressed(_ctx);
    @try {
        NSDraggingSession *session = [self beginDraggingSessionWithItems:items event:event source:self];
        if (session) {
            session.animatesToStartingPositionsOnCancelOrFail = NO;
            session.draggingFormation = NSDraggingFormationPile;
            return;
        }
    } @catch (NSException *exception) {
        NSLog(@"Evani Link could not start a file drag (%@)", exception.name);
    }
    if (!_ended) {
        _ended = YES;
        _failed = YES;
        el_released(_ctx,false);
        [self closeSession];
    }
}
- (void)tick:(NSTimer *)timer {
    BOOL expired = NSProcessInfo.processInfo.systemUptime >= _deadline;
    if (_ended) {
        if (expired && _queue.operationCount == 0) {
            _failed = _completed != _roots.count;
            [self closeSession];
        }
        return;
    }
    if (el_cancelled(_ctx) || expired) {
        // Close exactly once, even if AppKit never delivers an end
        // callback after a cancelled drag.
        if (_started) {
            escapeDrag();
            _ended = YES;
            el_released(_ctx,false);
        }
        _failed = expired;
        [self closeSession];
    }
}
@end

void el_start(void *ctx, const uint8_t *manifest, size_t size, const uint8_t *png, size_t len) {
    @autoreleasepool {
        NSData *data = [NSData dataWithBytes:manifest length:size];
        NSData *image = len ? [NSData dataWithBytes:png length:len] : nil;
        dispatch_async(dispatch_get_main_queue(), ^{
            prepare();
            if (el_cancelled(ctx)) { el_finish(ctx,0); return; }
            ELSource *source = [ELSource new];
            source.ctx = ctx;
            source.roots = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
            if (!source.roots.count) { source.failed = YES; return; }
            source.image = image ? [[NSImage alloc] initWithData:image] : nil;
            source.queue = [NSOperationQueue new];
            source.queue.maxConcurrentOperationCount = 1;
            source.deadline = NSProcessInfo.processInfo.systemUptime + 600;
            if (!sessions) sessions = [NSMutableSet set];
            [sessions addObject:source];
            CGPoint pos = currentPoint();
            source.starter = panel(source,pos,96);
            source.starter.ignoresMouseEvents = YES;
            source.watch = [NSTimer timerWithTimeInterval:.05 target:source selector:@selector(tick:) userInfo:nil repeats:YES];
            [NSRunLoop.mainRunLoop addTimer:source.watch forMode:NSRunLoopCommonModes];
            [source beginAtCursor];
        });
    }
}

NS_ASSUME_NONNULL_END
