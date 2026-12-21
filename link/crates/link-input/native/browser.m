// A torn-off browser tab can be a native window move with no public drag
// pasteboard. Identify the pressed tab off the event tap. Read an address
// only when the owner pushes that same gesture through a paired edge.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#include <stdatomic.h>

extern bool el_button(uint32_t number);
extern void el_cancel_local_drag(void);

static bool supportedBrowser(NSString *bundle) {
    static NSSet<NSString *> *browsers;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        browsers = [NSSet setWithArray:@[
            @"com.apple.safari", @"com.apple.safaritechnologypreview",
            @"com.microsoft.edgemac", @"com.microsoft.edgemac.beta",
            @"com.google.chrome", @"com.google.chrome.beta", @"org.chromium.chromium",
            @"org.mozilla.firefox", @"com.brave.browser", @"com.vivaldi.vivaldi",
            @"com.operasoftware.opera"
        ]];
    });
    return bundle && [browsers containsObject:bundle.lowercaseString];
}

static bool tabRole(NSString *role, NSString *subrole, NSString *parent) {
    if ([subrole isEqual:@"AXTabButton"] || [role isEqual:@"AXTab"]) return true;
    return [parent isEqual:@"AXTabGroup"] &&
        ([role isEqual:@"AXRadioButton"] || [role isEqual:@"AXButton"]);
}

static NSString *webAddress(id value) {
    NSURL *url = nil;
    if ([value isKindOfClass:NSURL.class]) url = value;
    if ([value isKindOfClass:NSString.class] && [value length] <= 8192)
        url = [NSURL URLWithString:value];
    NSString *scheme = url.scheme.lowercaseString;
    if (!([scheme isEqual:@"https"] || [scheme isEqual:@"http"]) ||
        !url.host.length || url.user || url.password) return nil;
    return url.absoluteString;
}

static id browserAttribute(id object, CFStringRef key) {
    if (!object || CFGetTypeID((__bridge CFTypeRef)object) != AXUIElementGetTypeID()) return nil;
    AXUIElementRef element = (__bridge AXUIElementRef)object;
    AXUIElementSetMessagingTimeout(element,.08);
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(element,key,&value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

static dispatch_queue_t tabQueue(void) {
    static dispatch_queue_t queue;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        queue = dispatch_queue_create("app.evani.link.tab", DISPATCH_QUEUE_SERIAL);
    });
    return queue;
}
static atomic_uint_fast64_t buttonSequence;
// Accessed only from tabQueue. No title, page content or URL is cached.
static id pressedTab;
static pid_t pressedPID;
static uint64_t pressedSequence;

static void rememberTab(CGPoint point, uint64_t sequence) {
    if (!AXIsProcessTrusted()) return;
    AXUIElementRef system = AXUIElementCreateSystemWide();
    AXUIElementRef hit = NULL;
    AXUIElementSetMessagingTimeout(system,.1);
    AXError err = AXUIElementCopyElementAtPosition(system,point.x,point.y,&hit);
    CFRelease(system);
    if (err != kAXErrorSuccess || !hit) return;
    id object = CFBridgingRelease(hit);
    pid_t pid = -1;
    if (AXUIElementGetPid(hit,&pid) != kAXErrorSuccess ||
        !supportedBrowser([NSRunningApplication runningApplicationWithProcessIdentifier:pid].bundleIdentifier)) return;
    id tab = nil;
    for (int n=0; object && n<18 && sequence==atomic_load(&buttonSequence); n++) {
        NSString *role = browserAttribute(object,kAXRoleAttribute);
        // Never confuse an ARIA tab or text in the page with browser chrome.
        if (!role || [role isEqual:@"AXWebArea"] || [role isEqual:@"AXApplication"] ||
            [role isEqual:@"AXTextField"] || [role isEqual:@"AXTextArea"]) return;
        if ([role isEqual:@"AXWindow"]) {
            if (tab && sequence==atomic_load(&buttonSequence)) {
                pressedTab = tab;
                pressedPID = pid;
                pressedSequence = sequence;
            }
            return;
        }
        id parent = browserAttribute(object,kAXParentAttribute);
        if (!tab && tabRole(role,browserAttribute(object,kAXSubroleAttribute),
                                browserAttribute(parent,kAXRoleAttribute))) tab = object;
        object = parent;
    }
}

void el_tab_button(bool down, int32_t x, int32_t y) {
    uint64_t sequence = atomic_fetch_add(&buttonSequence,1)+1;
    dispatch_async(tabQueue(), ^{
        @autoreleasepool {
            if (sequence != atomic_load(&buttonSequence)) return;
            pressedTab = nil;
            pressedSequence = 0;
            if (down) rememberTab(CGPointMake(x,y),sequence);
        }
    });
}

static bool foregroundBrowser(pid_t pid) {
    NSRunningApplication *app = NSWorkspace.sharedWorkspace.frontmostApplication;
    return app.processIdentifier == pid && supportedBrowser(app.bundleIdentifier);
}

// Only the selected tab in its own focused window can fall back to the
// window's document URL. Never inspect a text field or an arbitrary window.
static NSString *addressAtEdge(void) {
    if (!pressedTab || !foregroundBrowser(pressedPID)) return nil;
    NSString *direct = webAddress(browserAttribute(pressedTab,kAXURLAttribute));
    if (direct) return direct;
    id selected = browserAttribute(pressedTab,kAXSelectedAttribute);
    if (![selected isKindOfClass:NSNumber.class])
        selected = browserAttribute(pressedTab,kAXValueAttribute);
    if (![selected isKindOfClass:NSNumber.class] || ![selected boolValue]) return nil;
    id window = browserAttribute(pressedTab,kAXWindowAttribute);
    if (!window) return nil;
    id app = CFBridgingRelease(AXUIElementCreateApplication(pressedPID));
    if (![window isEqual:browserAttribute(app,kAXFocusedWindowAttribute)]) return nil;
    NSString *document = webAddress(browserAttribute(window,kAXDocumentAttribute));
    if (document) return document;
    // Some browsers expose the address only on the top-level web area.
    // Stop at that boundary, never inspect page elements, forms or frames.
    NSMutableArray *queue = [NSMutableArray arrayWithObject:window];
    for (NSUInteger i=0; i<queue.count && i<72; i++) {
        id element = queue[i];
        NSString *role = browserAttribute(element,kAXRoleAttribute);
        if ([role isEqual:@"AXWebArea"]) return webAddress(browserAttribute(element,kAXURLAttribute));
        if (![role isEqual:@"AXWindow"] && ![role isEqual:@"AXGroup"] &&
            ![role isEqual:@"AXSplitGroup"] && ![role isEqual:@"AXScrollArea"]) continue;
        NSArray *children = browserAttribute(element,kAXChildrenAttribute);
        if (![children isKindOfClass:NSArray.class]) continue;
        for (id child in children) {
            if (queue.count >= 72) break;
            [queue addObject:child];
        }
    }
    return nil;
}

// The time-limited block keeps no caller buffers. A slow or unresponsive
// browser cannot delay a normal drag or cancel a subsequent gesture.
uint64_t el_tab_address(char *dst, size_t capacity) {
    @autoreleasepool {
        uint64_t sequence = atomic_load(&buttonSequence);
        if (!sequence || !el_button(0)) return 0;
        __block NSString *address = nil;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        dispatch_async(tabQueue(), ^{
            @autoreleasepool {
                if (pressedSequence == sequence && sequence == atomic_load(&buttonSequence))
                    address = addressAtEdge();
                dispatch_semaphore_signal(done);
            }
        });
        if (dispatch_semaphore_wait(done,dispatch_time(DISPATCH_TIME_NOW,220*NSEC_PER_MSEC)) ||
            !address || sequence != atomic_load(&buttonSequence)) return 0;
        const char *bytes = address.UTF8String;
        if (!bytes || strlen(bytes)>=capacity) return 0;
        memcpy(dst,bytes,strlen(bytes)+1);
        return sequence;
    }
}

bool el_take_tab(uint64_t sequence) {
    @autoreleasepool {
        if (!sequence || sequence != atomic_load(&buttonSequence) || !el_button(0)) return false;
        // The browser may have changed since the lookup. Only end a drag
        // belonging to the same process, after Rust has checked the URL.
        __block pid_t pid = -1;
        dispatch_sync(tabQueue(), ^{
            if (pressedSequence == sequence) pid = pressedPID;
        });
        if (pid <= 0 || !foregroundBrowser(pid) || !el_button(0) ||
            sequence != atomic_load(&buttonSequence)) return false;
        el_cancel_local_drag();
        return true;
    }
}

// Ask Launch Services which browser owns this scheme using a reserved host.
// A site with an associated native app must still open in the user's browser.
static NSURL *browserForScheme(NSString *scheme) {
    if (![scheme isEqual:@"https"] && ![scheme isEqual:@"http"]) return nil;
    NSURL *probe = [NSURL URLWithString:[scheme stringByAppendingString:@"://example.invalid/"]];
    return [NSWorkspace.sharedWorkspace URLForApplicationToOpenURL:probe];
}

bool el_open_website(const char *address) {
    @autoreleasepool {
        NSString *checked = webAddress([NSString stringWithUTF8String:address]);
        if (!checked || NSThread.isMainThread) return false;
        NSURL *url = [NSURL URLWithString:checked];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block BOOL opened = NO;
        dispatch_async(dispatch_get_main_queue(), ^{
            NSURL *browser = browserForScheme(url.scheme.lowercaseString);
            if (!browser) {
                dispatch_semaphore_signal(done);
                return;
            }
            [NSWorkspace.sharedWorkspace openURLs:@[url] withApplicationAtURL:browser
                configuration:NSWorkspaceOpenConfiguration.configuration
                completionHandler:^(NSRunningApplication *app, NSError *error) {
                    opened = app != nil && error == nil;
                    dispatch_semaphore_signal(done);
                }];
        });
        return dispatch_semaphore_wait(done,dispatch_time(DISPATCH_TIME_NOW,15*NSEC_PER_SEC)) == 0 && opened;
    }
}
