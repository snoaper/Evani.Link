// The camera writer runs only in the signed Mac agent. It has no permissions
// to register a system extension or to open the physical Mac camera.
#import "Identity.h"
#import <CoreMediaIO/CMIOSampleBuffer.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>

typedef struct {
    CMIODeviceID device;
    CMIOStreamID stream;
    CMSimpleQueueRef queue;
    CVPixelBufferPoolRef pool;
    uint64_t sequence;
} ELConnection;

static BOOL ELRead(CMIOObjectID object, UInt32 selector, UInt32 scope, void *out, UInt32 length) {
    CMIOObjectPropertyAddress addr = {selector,scope,kCMIOObjectPropertyElementMain};
    UInt32 copied = 0;
    return CMIOObjectGetPropertyData(object,&addr,0,NULL,length,&copied,out) == 0 && copied == length;
}

typedef BOOL (*ELGetProperty)(CMIOObjectID, UInt32, UInt32, void *, UInt32);

// A device with a matching UID must also be owned by our CMIO extension.
// A legacy plug-in or an unrelated provider cannot stand in for it.
static BOOL ELProviderMatches(CMIODeviceID device, ELGetProperty readProperty) {
    CMIOObjectID plugin = kCMIOObjectUnknown;
    UInt32 extension = 0;
    CFStringRef bundle = NULL;
    if (!readProperty(device, kCMIODevicePropertyPlugIn, kCMIOObjectPropertyScopeGlobal, &plugin, sizeof(plugin))
        || plugin == kCMIOObjectUnknown
        || !readProperty(plugin, kCMIOPlugInPropertyIsExtension, kCMIOObjectPropertyScopeGlobal, &extension, sizeof(extension))
        || extension != 1
        || !readProperty(plugin, kCMIOPlugInPropertyBundleID, kCMIOObjectPropertyScopeGlobal, &bundle, sizeof(bundle))
        || !bundle) return NO;
    BOOL matches = CFEqual(bundle, (__bridge CFStringRef)EL_BUNDLE);
    CFRelease(bundle);
    return matches;
}

static int ELRequested(CMIOStreamID stream) {
    CFStringRef state = NULL;
    if (!ELRead(stream,EL_PROPERTY,kCMIOObjectPropertyScopeGlobal,&state,sizeof(state)) || !state) return -1;
    id raw = CFBridgingRelease(state);
    if (![raw isKindOfClass:NSString.class]) return -1;
    if ([raw isEqual:EL_REQUESTED]) return 1;
    if ([raw isEqual:EL_IDLE]) return 0;
    return -1;
}

static BOOL ELResolve(ELConnection *connection) {
    CFStringRef uid = (__bridge CFStringRef)EL_DEVICE_UID;
    CMIODeviceID device = 0;
    AudioValueTranslation lookup = {&uid,sizeof(uid),&device,sizeof(device)};
    if (!ELRead(kCMIOObjectSystemObject,kCMIOHardwarePropertyDeviceForUID,kCMIOObjectPropertyScopeGlobal,&lookup,sizeof(lookup))
        || !device) return NO;
    CFStringRef identifier = NULL;
    if (!ELRead(device,kCMIODevicePropertyDeviceUID,kCMIOObjectPropertyScopeGlobal,&identifier,sizeof(identifier)) || !identifier) return NO;
    BOOL matches = CFEqual(identifier,uid);
    CFRelease(identifier);
    if (!matches || !ELProviderMatches(device, ELRead)) return NO;
    CMIOStreamID stream = 0;
    UInt32 direction = 1;
    // Exactly one writer stream. Do not select by device index or localized name.
    if (!ELRead(device,kCMIODevicePropertyStreams,kCMIODevicePropertyScopeOutput,&stream,sizeof(stream))
        || !stream || !ELRead(stream,kCMIOStreamPropertyDirection,kCMIOObjectPropertyScopeGlobal,&direction,sizeof(direction))
        || direction != 0 || ELRequested(stream) < 0) return NO;
    connection->device = device;
    connection->stream = stream;
    return YES;
}

static BOOL ELBundled(void) {
    // The setup screen is available only in the signed edition that contains
    // this team's matching system extension. An ad hoc build is preview only.
    NSString *team = ELOwnTeam(EL_AGENT);
    if (!team) return NO;
    NSString *path = [[NSProcessInfo.processInfo.arguments.firstObject stringByStandardizingPath] stringByResolvingSymlinksInPath];
    NSString *base = @"/Applications/Evani.Link.app/Contents";
    if (![path isEqual:[base stringByAppendingPathComponent:@"MacOS/evani-link-agent"]]) return NO;
    NSURL *bundle = [NSURL fileURLWithPath:[base stringByAppendingPathComponent:
        @"Library/SystemExtensions/app.evani.link.camera.systemextension"] isDirectory:YES];
    SecStaticCodeRef ext = NULL;
    if (SecStaticCodeCreateWithPath((__bridge CFURLRef)bundle, kSecCSDefaultFlags, &ext)) return NO;
    NSString *match = [NSString stringWithFormat:
        @"anchor apple generic and identifier \"%@\" and certificate leaf[subject.OU] = \"%@\"",EL_BUNDLE,team];
    SecRequirementRef req = NULL;
    BOOL ok = !SecRequirementCreateWithString((__bridge CFStringRef)match,kSecCSDefaultFlags,&req) &&
        SecStaticCodeCheckValidity(ext,kSecCSStrictValidate,req)==errSecSuccess;
    if (req) CFRelease(req);
    CFRelease(ext);
    return ok;
}

// -1 is the unsigned or incomplete edition. 0 needs user setup. 1 is ready.
int el_camera_setup(void) {
    @autoreleasepool {
        if (!ELBundled()) return -1;
        ELConnection candidate = {0};
        return ELResolve(&candidate) ? 1 : 0;
    }
}

void *el_camera_connect(void) {
    @autoreleasepool {
        if (!ELBundled()) return NULL;
        ELConnection *c = calloc(1,sizeof(*c));
        if (!c) return NULL;
        if (!ELResolve(c) || !(c->pool=ELPool())) { free(c); return NULL; }
        return c;
    }
}

static void ELStop(ELConnection *c) {
    if (c->queue) {
        CMIODeviceStopStream(c->device,c->stream);
        CFRelease(c->queue);
        c->queue = NULL;
    }
}

void el_camera_disconnect(void *ctx) {
    @autoreleasepool {
        ELConnection *c = ctx;
        if (!c) return;
        ELStop(c);
        CVPixelBufferPoolRelease(c->pool);
        free(c);
    }
}

// Poll the **source** demand through a read-only property. Looking at the
// whole device's running state would count the agent's own writer as a reader.
int el_camera_demand(void *ctx) {
    @autoreleasepool {
        ELConnection *c = ctx;
        if (!c) return -1;
        int wanted = ELRequested(c->stream);
        if (wanted != 1) { ELStop(c); return wanted; }
        if (!c->queue) {
            CMSimpleQueueRef queue = NULL;
            if (CMIOStreamCopyBufferQueue(c->stream,NULL,NULL,&queue) || !queue) return -1;
            if (CMIODeviceStartStream(c->device,c->stream)) { CFRelease(queue); return -1; }
            c->sequence=0;
            c->queue=queue;
        }
        return 1;
    }
}

static BOOL ELWrite(ELConnection *c, const uint8_t *bytes, size_t length) {
    if (!c || !c->queue || (bytes ? length != EL_NV12 : length != 0)) return NO;
    // Drop under backpressure. Do not hold or replay older frames.
    if (CMSimpleQueueGetCount(c->queue) >= CMSimpleQueueGetCapacity(c->queue)) return YES;
    CVPixelBufferRef image = ELPixels(c->pool,bytes,length);
    if (!image) return NO;
    CMVideoFormatDescriptionRef desc = NULL;
    CMSampleBufferRef sample = NULL;
    CMSampleTimingInfo timing = {ELPeriod(),ELNow(),kCMTimeInvalid};
    OSStatus status = CMVideoFormatDescriptionCreateForImageBuffer(NULL,image,&desc);
    if (!status) status = CMIOSampleBufferCreateForImageBuffer(NULL,image,desc,&timing,++c->sequence,0,&sample);
    if (desc) CFRelease(desc);
    CVPixelBufferRelease(image);
    if (status || !sample) return NO;
    // The owning sample reference transfers to the stream on enqueue.
    if (CMSimpleQueueEnqueue(c->queue,sample)) { CFRelease(sample); return NO; }
    return YES;
}

int el_camera_push(void *ctx,const uint8_t *bytes,size_t length) {
    @autoreleasepool { return ELWrite(ctx,bytes,length) ? 1 : 0; }
}

// The peer negotiated JPEG at up to 720p. Read dimensions and type before
// decoding and draw only into the caller's fixed-size BGRA scratch buffer.
int el_camera_decode(const uint8_t *bytes,size_t length,uint8_t *bgra,size_t capacity,
                     uint32_t *width,uint32_t *height) {
    if (!bytes || length < 4 || length > 4*1024*1024 || bytes[0]!=0xff || bytes[1]!=0xd8 ||
        !bgra || !width || !height || capacity != EL_WIDTH * EL_HEIGHT * 4) return 0;
    @autoreleasepool {
        NSData *data = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
        CGImageSourceRef src=CGImageSourceCreateWithData((__bridge CFDataRef)data,NULL);
        if (!src) return 0;
        BOOL ok=NO;
        CGImageRef image=NULL;
        CGContextRef context=NULL;
        CFStringRef type=CGImageSourceGetType(src);
        if (type && CFEqual(type,CFSTR("public.jpeg")) && CGImageSourceGetCount(src)==1 &&
            CGImageSourceGetStatus(src)==kCGImageStatusComplete) {
            NSDictionary *d=CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(src,0,NULL));
            NSUInteger w=[d[(__bridge id)kCGImagePropertyPixelWidth] unsignedIntegerValue];
            NSUInteger h=[d[(__bridge id)kCGImagePropertyPixelHeight] unsignedIntegerValue];
            if (w>=2 && h>=2 && w<=EL_WIDTH && h<=EL_HEIGHT) {
                image=CGImageSourceCreateImageAtIndex(src,0,NULL);
                if (image && CGImageGetWidth(image)==w && CGImageGetHeight(image)==h && CGImageSourceGetStatusAtIndex(src,0)==kCGImageStatusComplete) {
                    CGColorSpaceRef space=CGColorSpaceCreateDeviceRGB();
                    if (space) {
                        context=CGBitmapContextCreate(bgra,w,h,8,w*4,space,kCGImageAlphaNoneSkipFirst|kCGBitmapByteOrder32Little);
                        CGColorSpaceRelease(space);
                    }
                    if (context) {
                        CGContextDrawImage(context,CGRectMake(0,0,w,h),image);
                        *width=(uint32_t)w; *height=(uint32_t)h; ok=YES;
                    }
                }
            }
        }
        if (context) CGContextRelease(context);
        if (image) CGImageRelease(image);
        CFRelease(src);
        return ok ? 1 : 0;
    }
}
