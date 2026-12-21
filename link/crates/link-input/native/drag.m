// AppKit belongs to the main thread. File contents stay on the paired
// stream until a real release over a destination on this Mac.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ApplicationServices/ApplicationServices.h>
#import <QuartzCore/QuartzCore.h>
#include <unistd.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

NS_ASSUME_NONNULL_BEGIN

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

bool el_hardware_left(void) {
    return CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, kCGMouseButtonLeft);
}

// Secure Keyboard Entry can belong to a password field inside a normal
// unlocked app. A login session or a system authentication screen is never
// eligible. No UI contents or protected values are inspected.
bool el_regular_app_on_console(void) {
    @autoreleasepool {
        NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
        if (![session[(__bridge NSString *)kCGSessionOnConsoleKey] boolValue] ||
            ![session[(__bridge NSString *)kCGSessionLoginDoneKey] boolValue] ||
            [session[@"CGSSessionScreenIsLocked"] boolValue]) return false;
        NSRunningApplication *app = NSWorkspace.sharedWorkspace.frontmostApplication;
        NSString *name = app.bundleIdentifier;
        return app && name.length && app.activationPolicy == NSApplicationActivationPolicyRegular &&
            ![name isEqual:@"com.apple.loginwindow"] && ![name isEqual:@"com.apple.SecurityAgent"] &&
            ![name isEqual:@"com.apple.systempreferences"] && ![name isEqual:@"com.apple.CoreServicesUIAgent"];
    }
}

void el_cancel_local_drag(void) {
    escapeDrag();
    post(CGEventCreateMouseEvent(NULL,kCGEventLeftMouseUp,currentPoint(),kCGMouseButtonLeft));
}

// End the browser's own gesture at the session level. A fabricated HID
// mouse-up can swallow the subsequent physical release while a tab is held.
// The physical button table must keep reflecting the user's actual hand.
void el_cancel_web_drag(void) {
    escapeDrag();
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (!source) return;
    CGEventRef up = CGEventCreateMouseEvent(source,kCGEventLeftMouseUp,currentPoint(),kCGMouseButtonLeft);
    if (up) {
        CGEventSetIntegerValueField(up,kCGEventSourceUserData,0x45764C6B);
        CGEventPost(kCGSessionEventTap,up);
        CFRelease(up);
    }
    CFRelease(source);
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

// The cursor guard uses the same accessory application and nonactivating
// window setup as the Mac drag receiver. Call only on the main thread.
void el_prepare_app(void) { prepare(); }
NSPanel *el_input_panel(NSView *view, CGPoint point, CGFloat side) {
    return panel(view,point,side);
}

// Never consult the general clipboard or a previous drag. Read only the
// draggingInfo of a live operation that actually entered the catcher.
static id _Nullable el_read_drag(NSPasteboard *board) {
    NSMutableArray *files = [NSMutableArray array];
    NSString *site = nil;
    NSArray *urls = [board availableTypeFromArray:@[NSPasteboardTypeFileURL,NSPasteboardTypeURL]]
        ? [board readObjectsForClasses:@[NSURL.class] options:@{}] : nil;
    for (NSURL *url in urls) {
        if (url.fileURL && url.path.isAbsolutePath) [files addObject:url.path];
        else if ([url.scheme.lowercaseString isEqual:@"https"] || [url.scheme.lowercaseString isEqual:@"http"])
            site = url.absoluteString;
    }
    if (files.count) return files;
    if (site) return urls.count == 1 ? site : nil;
    // Safari can supply a list of URLs and titles rather than a public.url.
    // Accept a single address from the active drag, never general text.
    id web = [board propertyListForType:@"WebURLsWithTitlesPboardType"];
    if ([web isKindOfClass:NSArray.class] && [web count] == 2 &&
        [web[0] isKindOfClass:NSArray.class] && [web[0] count] == 1 &&
        [web[0][0] isKindOfClass:NSString.class]) {
        NSURL *url = [NSURL URLWithString:web[0][0]];
        if ([url.scheme.lowercaseString isEqual:@"https"] || [url.scheme.lowercaseString isEqual:@"http"])
            return url.absoluteString;
    }
    return nil;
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
            if ([item isKindOfClass:NSString.class]) el_cancel_web_drag();
            else el_cancel_local_drag();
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
            [view registerForDraggedTypes:@[NSPasteboardTypeFileURL,NSPasteboardTypeURL,@"WebURLsWithTitlesPboardType"]];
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

// An incoming drag has a real mouse button on just one machine. AppKit
// cancels a native dragging session if that local button isn't down.
// Display a non-activating thumbnail and let the input service commit the
// release. No fake clicks, clipboard reads or button-state polling.
static NSPoint cocoaPoint(CGPoint p) {
    return NSMakePoint(p.x, NSMaxY(NSScreen.screens.firstObject.frame)-p.y);
}

static NSScreen *screenAt(NSPoint p) {
    for (NSScreen *s in NSScreen.screens) {
        if (NSPointInRect(p,s.frame)) return s;
    }
    return NSScreen.screens.firstObject;
}

static NSURL * _Nullable desktopFolder(void) {
    return [NSFileManager.defaultManager URLsForDirectory:NSDesktopDirectory
        inDomains:NSUserDomainMask].firstObject;
}

static id _Nullable attr(AXUIElementRef element, CFStringRef attribute) {
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(element,attribute,&value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

// Finder alone can supply a folder. Never interpret text in an arbitrary
// app, a network URL, a package or a file name as a destination.
static NSURL * _Nullable usableFolder(id value) {
    NSURL *url = nil;
    if ([value isKindOfClass:NSURL.class]) url = value;
    else if ([value isKindOfClass:NSString.class] && [value hasPrefix:@"file:"])
        url = [NSURL URLWithString:value];
    if (!url.fileURL || !url.path.isAbsolutePath ||
        (url.host.length && ![url.host isEqual:@"localhost"])) return nil;
    NSNumber *isDir = nil;
    NSNumber *package = nil;
    if (![url getResourceValue:&isDir forKey:NSURLIsDirectoryKey error:nil] || !isDir.boolValue ||
        ![url getResourceValue:&package forKey:NSURLIsPackageKey error:nil] || package.boolValue)
        return nil;
    return url;
}

static NSURL * _Nullable finderFolder(CGPoint pos) {
    if (!AXIsProcessTrusted()) return nil;
    AXUIElementRef system = AXUIElementCreateSystemWide();
    AXUIElementRef hit = NULL;
    AXUIElementSetMessagingTimeout(system,.3);
    AXError err = AXUIElementCopyElementAtPosition(system,pos.x,pos.y,&hit);
    CFRelease(system);
    if (err != kAXErrorSuccess || !hit) return nil;
    id object = CFBridgingRelease(hit);
    pid_t pid = -1;
    if (AXUIElementGetPid(hit,&pid) != kAXErrorSuccess ||
        ![[NSRunningApplication runningApplicationWithProcessIdentifier:pid].bundleIdentifier
            isEqualToString:@"com.apple.finder"]) return nil;
    // Prefer a folder icon to its enclosing window. Bound the parent walk
    // and only accept an actual file URL from Finder.
    AXUIElementSetMessagingTimeout(hit,.25);
    for (int n=0; object && n<10; n++) {
        if (CFGetTypeID((__bridge CFTypeRef)object) != AXUIElementGetTypeID()) break;
        AXUIElementRef current = (__bridge AXUIElementRef)object;
        NSString *role = attr(current,kAXRoleAttribute);
        if ([role isEqual:@"AXApplication"]) break;
        NSURL *folder = usableFolder(attr(current,kAXURLAttribute));
        if (folder) return folder;
        if ([role isEqual:@"AXWindow"]) return usableFolder(attr(current,kAXDocumentAttribute));
        if ([role isEqual:@"AXDesktop"] || [attr(current,kAXSubroleAttribute) isEqual:@"AXDesktop"])
            return desktopFolder();
        object = attr(current,kAXParentAttribute);
    }
    return nil;
}

static NSPanel *floatingPanel(NSSize size) {
    NSPanel *win = [[NSPanel alloc] initWithContentRect:(NSRect){NSZeroPoint,size}
        styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
        backing:NSBackingStoreBuffered defer:NO];
    win.opaque = NO;
    win.releasedWhenClosed = NO;
    win.backgroundColor = NSColor.clearColor;
    win.ignoresMouseEvents = YES;
    win.hidesOnDeactivate = NO;
    win.hasShadow = YES;
    win.level = NSStatusWindowLevel;
    win.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                            NSWindowCollectionBehaviorFullScreenAuxiliary |
                            NSWindowCollectionBehaviorIgnoresCycle;
    return win;
}

static NSTextField *label(NSString *text, NSRect r, CGFloat size, NSFontWeight weight) {
    NSTextField *field = [NSTextField labelWithString:text];
    field.frame = r;
    field.font = [NSFont systemFontOfSize:size weight:weight];
    field.textColor = NSColor.whiteColor;
    field.alignment = NSTextAlignmentCenter;
    field.lineBreakMode = NSLineBreakByTruncatingMiddle;
    field.maximumNumberOfLines = 1;
    return field;
}

@interface ELDragPreview : NSObject
@property(nonatomic,strong) NSPanel *badge;
@property(nonatomic,strong) NSPanel *target;
@property(nonatomic,strong) NSImageView *thumbnail;
@property(nonatomic,strong) NSTextField *hint;
@property(nonatomic,strong) NSTimer *timer;
@property(nonatomic) NSRect destination;
@property(nonatomic) BOOL hovered;
@end

@implementation ELDragPreview
- (void)moveTargetTo:(NSPoint)p within:(NSRect)visible {
    NSSize card = _target.frame.size;
    NSRect area = NSMakeRect(round(NSMidX(visible)-card.width/2),
        NSMaxY(visible)-card.height-16,card.width,card.height);
    if (!NSEqualRects(_destination,area)) {
        _destination = area;
        [_target setFrameOrigin:area.origin];
    }
    BOOL hover = NSPointInRect(p,area);
    if (hover != _hovered) {
        _hovered = hover;
        _target.contentView.layer.backgroundColor = (hover ?
            [NSColor colorWithRed:.03 green:.34 blue:.84 alpha:.98] :
            [NSColor colorWithWhite:.12 alpha:.94]).CGColor;
        _hint.stringValue = hover ? @"Release to copy" : @"Release anywhere • Esc cancels";
    }
}
- (void)moveTo:(NSPoint)p {
    NSRect visible = screenAt(p).visibleFrame;
    if (_target) [self moveTargetTo:p within:visible];
    NSSize size = _badge.frame.size;
    CGFloat bx = p.x + 14;
    if (bx + size.width > NSMaxX(visible)) bx = p.x - 14 - size.width;
    CGFloat by = MIN(NSMaxY(visible)-size.height, MAX(NSMinY(visible),p.y-size.height+12));
    [_badge setFrameOrigin:NSMakePoint(round(bx),round(by))];
}
- (void)showSite:(NSString *)host {
    _badge = floatingPanel(NSMakeSize(246,62));
    NSView *body = _badge.contentView;
    body.wantsLayer = YES;
    body.layer.backgroundColor = [NSColor colorWithRed:.065 green:.11 blue:.185 alpha:.96].CGColor;
    body.layer.cornerRadius = 13;
    body.layer.masksToBounds = YES;
    NSImageView *globe = [[NSImageView alloc] initWithFrame:NSMakeRect(13,17,28,28)];
    globe.image = [NSImage imageWithSystemSymbolName:@"globe" accessibilityDescription:@"Website"];
    globe.symbolConfiguration = [NSImageSymbolConfiguration configurationWithPointSize:23 weight:NSFontWeightRegular];
    globe.contentTintColor = [NSColor colorWithRed:.41 green:.76 blue:1 alpha:1];
    [body addSubview:globe];
    NSTextField *title = label(host,NSMakeRect(48,30,187,20),14,NSFontWeightSemibold);
    title.alignment = NSTextAlignmentLeft;
    [body addSubview:title];
    NSTextField *subtitle = label(@"Release to open  ·  Esc cancels",NSMakeRect(48,11,190,17),12,NSFontWeightRegular);
    subtitle.alignment = NSTextAlignmentLeft;
    subtitle.textColor = [NSColor colorWithRed:.78 green:.85 blue:.96 alpha:1];
    [body addSubview:subtitle];
    [self followPointer];
}
- (void)show:(NSImage *)image title:(NSString *)title {
    _badge = floatingPanel(NSMakeSize(144,105));
    NSView *body = _badge.contentView;
    body.wantsLayer = YES;
    body.layer.backgroundColor = [NSColor colorWithWhite:.12 alpha:.87].CGColor;
    body.layer.cornerRadius = 13;
    body.layer.masksToBounds = YES;
    _thumbnail = [[NSImageView alloc] initWithFrame:NSMakeRect(32,23,80,76)];
    _thumbnail.imageScaling = NSImageScaleProportionallyUpOrDown;
    _thumbnail.image = image;
    [body addSubview:_thumbnail];
    [body addSubview:label(title,NSMakeRect(6,5,132,16),11,NSFontWeightMedium)];
    _target = floatingPanel(NSMakeSize(242,62));
    body = _target.contentView;
    body.wantsLayer = YES;
    body.layer.cornerRadius = 16;
    body.layer.masksToBounds = YES;
    body.layer.backgroundColor = [NSColor colorWithWhite:.12 alpha:.94].CGColor;
    [body addSubview:label(@"Copy to Desktop",NSMakeRect(8,30,226,20),15,NSFontWeightSemibold)];
    _hint = label(@"Release anywhere • Esc cancels",NSMakeRect(8,10,226,17),12,NSFontWeightRegular);
    [body addSubview:_hint];
    [self followPointer];
}
- (void)followPointer {
    [self moveTo:NSEvent.mouseLocation];
    [_target orderFrontRegardless];
    [_badge orderFrontRegardless];
    __weak ELDragPreview *weak = self;
    _timer = [NSTimer timerWithTimeInterval:1.0/60 repeats:YES block:^(NSTimer *timer) {
        (void)timer;
        [weak moveTo:NSEvent.mouseLocation];
    }];
    [NSRunLoop.mainRunLoop addTimer:_timer forMode:NSRunLoopCommonModes];
}
- (void)hide {
    [_timer invalidate];
    [_badge orderOut:nil];
    [_target orderOut:nil];
}
@end

void * _Nullable el_site_badge(const char *host) {
    @autoreleasepool {
        __block void *opaque = NULL;
        dispatch_sync(dispatch_get_main_queue(), ^{
            prepare();
            ELDragPreview *preview = [ELDragPreview new];
            @try {
                [preview showSite:[NSString stringWithUTF8String:host]];
                if (preview.badge.isVisible) opaque = (__bridge_retained void *)preview;
                else [preview hide];
            } @catch (NSException *exception) {
                [preview hide];
            }
        });
        return opaque;
    }
}

void el_close_site_badge(void *opaque) {
    dispatch_sync(dispatch_get_main_queue(), ^{
        ELDragPreview *preview = (__bridge_transfer ELDragPreview *)opaque;
        [preview hide];
    });
}

// Both functions are called by one worker thread. The opaque reference
// holds only AppKit objects. No Rust pointers escape into deferred blocks.
void * _Nullable el_preview(const uint8_t *png, size_t len, const char *name,
                           size_t count, bool folder) {
    @autoreleasepool {
        __block void *opaque = NULL;
        dispatch_sync(dispatch_get_main_queue(), ^{
            prepare();
            ELDragPreview *preview = [ELDragPreview new];
            @try {
                NSString *first = [NSString stringWithUTF8String:name];
                NSString *title = count == 1 ? first :
                    [NSString stringWithFormat:@"%lu items",(unsigned long)count];
                NSImage *image = len ? [[NSImage alloc] initWithData:[NSData dataWithBytes:png length:len]] : nil;
                if (!image.isValid) {
                    NSString *ext = first.pathExtension;
                    UTType *type = folder ? UTTypeFolder :
                        (ext.length ? [UTType typeWithFilenameExtension:ext] : nil);
                    image = [NSWorkspace.sharedWorkspace iconForContentType:type ?: UTTypeData];
                }
                [preview show:image title:title];
                if (preview.badge.isVisible && preview.target.isVisible)
                    opaque = (__bridge_retained void *)preview;
                else [preview hide];
            } @catch (NSException *exception) {
                [preview hide];
                NSLog(@"Evani Link could not present an incoming file (%@)",exception.name);
            }
        });
        return opaque;
    }
}

// 0 = cancelled or off-display, 1 = folder, -1 = system error.
int el_finish_preview(void *opaque, bool commit, int32_t x, int32_t y, char *out, size_t cap) {
    @autoreleasepool {
        __block BOOL desktop = NO;
        __block BOOL onDisplay = NO;
        __block BOOL failed = NO;
        CGPoint point = CGPointMake(x,y);
        dispatch_sync(dispatch_get_main_queue(), ^{
            ELDragPreview *preview = (__bridge_transfer ELDragPreview *)opaque;
            @try {
                if (commit) {
                    NSPoint release = cocoaPoint(point);
                    desktop = NSPointInRect(release,preview.destination);
                    for (NSScreen *s in NSScreen.screens) {
                        // Quartz points include the top edge and exclude the bottom.
                        NSRect frame = s.frame;
                        if (release.x >= NSMinX(frame) && release.x < NSMaxX(frame) &&
                            release.y > NSMinY(frame) && release.y <= NSMaxY(frame)) {
                            onDisplay = YES;
                            break;
                        }
                    }
                }
                [preview hide];
            } @catch (NSException *exception) {
                failed = YES;
            }
        });
        if (failed) return -1;
        if (!commit || !onDisplay) return 0;
        // The real button-up is the user's drop. Window layers are unreliable
        // for Finder's desktop, widgets and Stage Manager. A recognised local
        // Finder folder wins. Every other on-screen release copies to Desktop.
        NSURL *url = desktop ? nil : finderFolder(point);
        if (!url) url = desktopFolder();
        if (!url) return -1;
        const char *path = url.fileSystemRepresentation;
        if (!path || strlen(path)>=cap) return -1;
        memcpy(out,path,strlen(path)+1);
        return 1;
    }
}

NS_ASSUME_NONNULL_END
