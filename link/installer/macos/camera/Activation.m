// The installed foreground application owns system-extension requests.
// Registration requires the macOS approval UI. The agent cannot submit one.
#import <SystemExtensions/SystemExtensions.h>
#import "Identity.h"

@interface ELActivation : NSObject <OSSystemExtensionRequestDelegate>
@property(nonatomic,strong) OSSystemExtensionRequest *request;
@property(nonatomic,strong) dispatch_semaphore_t response;
@property(atomic) int code;
@end
static ELActivation *active; // main queue only

static OSSystemExtensionReplacementAction ELChoose(NSString *oldID, NSString *oldVersion,
                                                   NSString *newID, NSString *newVersion) {
    if (![oldID isEqual:EL_BUNDLE] || ![newID isEqual:EL_BUNDLE] ||
        !oldVersion.length || !newVersion.length ||
        [newVersion compare:oldVersion options:NSNumericSearch]!=NSOrderedDescending)
        return OSSystemExtensionReplacementActionCancel;
    return OSSystemExtensionReplacementActionReplace;
}

@implementation ELActivation
- (instancetype)init {
    if (!(self = [super init])) return nil;
    _response = dispatch_semaphore_create(0);
    _code = -1;
    return self;
}
- (void)publish:(int)code final:(BOOL)final {
    self.code = code;
    dispatch_semaphore_signal(self.response);
    if (final && active == self) active = nil;
}
- (OSSystemExtensionReplacementAction)request:(OSSystemExtensionRequest *)request
    actionForReplacingExtension:(OSSystemExtensionProperties *)existing withExtension:(OSSystemExtensionProperties *)ext {
    return ELChoose(existing.bundleIdentifier,existing.bundleVersion,ext.bundleIdentifier,ext.bundleVersion);
}
- (void)requestNeedsUserApproval:(OSSystemExtensionRequest *)request {
    [self publish:1 final:NO];
}
- (void)request:(OSSystemExtensionRequest *)request didFinishWithResult:(OSSystemExtensionRequestResult)result {
    [self publish:result==OSSystemExtensionRequestCompleted ? 0 : 2 final:YES];
}
- (void)request:(OSSystemExtensionRequest *)request didFailWithError:(NSError *)error {
    [self publish:error.code==OSSystemExtensionErrorRequestCanceled ? -2 : -1 final:YES];
}
- (void)submit {
    if (active) { [self publish:1 final:YES]; return; }
    NSBundle *app = NSBundle.mainBundle;
    if (![app.bundleIdentifier isEqual:@"app.evani.link"] ||
        ![app.bundlePath.stringByResolvingSymlinksInPath isEqual:@"/Applications/Evani.Link.app"] ||
        !ELOwnTeam(@"app.evani.link")) {
        [self publish:-3 final:YES];
        return;
    }
    active = self;
    self.request = [OSSystemExtensionRequest activationRequestForExtension:EL_BUNDLE queue:dispatch_get_main_queue()];
    self.request.delegate = self;
    [OSSystemExtensionManager.sharedManager submitRequest:self.request];
}
@end

// Called on a blocking worker, never on a UI or audio thread. A pending
// system prompt remains owned by macOS, with this delegate retained.
int el_camera_activate(void) {
    @autoreleasepool {
        if (NSThread.isMainThread) return -1;
        ELActivation *op = [ELActivation new];
        dispatch_async(dispatch_get_main_queue(), ^{[op submit];});
        if (dispatch_semaphore_wait(op.response, dispatch_time(DISPATCH_TIME_NOW,15*NSEC_PER_SEC))) return 1;
        return op.code;
    }
}
