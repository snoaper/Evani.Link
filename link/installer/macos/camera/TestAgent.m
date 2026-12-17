// Exercise the real frame queue in memory. No DAL stream, camera or agent.
#import "Agent.m"
#include <assert.h>

static unsigned fixture = 0;
static BOOL FakeProperty(CMIOObjectID obj, UInt32 key, UInt32 scope, void *out, UInt32 length) {
    assert(scope == kCMIOObjectPropertyScopeGlobal);
    switch (key) {
        case kCMIODevicePropertyPlugIn:
            assert(obj == 42 && length == sizeof(CMIOObjectID));
            *(CMIOObjectID *)out = fixture == 1 ? kCMIOObjectUnknown : 73;
            return YES;
        case kCMIOPlugInPropertyIsExtension:
            assert(obj == 73 && length == sizeof(UInt32));
            *(UInt32 *)out = fixture == 2 ? 0 : 1;
            return YES;
        case kCMIOPlugInPropertyBundleID:
            assert(obj == 73 && length == sizeof(CFStringRef));
            if (fixture == 3) return NO;
            *(CFStringRef *)out = CFBridgingRetain(fixture == 4 ? @"other.camera" : EL_BUNDLE);
            return YES;
        default: assert(0);
    }
}

static void checkProvider(void) {
    assert(ELProviderMatches(42, FakeProperty));
    for (fixture = 1; fixture <= 4; ++fixture) assert(!ELProviderMatches(42, FakeProperty));
}

static void checkJPEG(void) {
    // 48 x 32, red on top and blue below.
    uint8_t test[48 * 32 * 4];
    for (size_t y=0;y<32;y++) for (size_t x=0;x<48;x++) {
        uint8_t *p=test+(y*48+x)*4;
        p[0]=y<16?0:255; p[1]=0; p[2]=255-p[0]; p[3]=255;
    }
    CGColorSpaceRef space=CGColorSpaceCreateDeviceRGB();
    CGContextRef canvas=CGBitmapContextCreate(test,48,32,8,48*4,space,kCGImageAlphaNoneSkipFirst|kCGBitmapByteOrder32Little);
    CGImageRef image=CGBitmapContextCreateImage(canvas);
    NSMutableData *data=[NSMutableData data];
    CGImageDestinationRef out=CGImageDestinationCreateWithData((__bridge CFMutableDataRef)data,CFSTR("public.jpeg"),1,NULL);
    CGImageDestinationAddImage(out,image,NULL);
    assert(CGImageDestinationFinalize(out));
    CFRelease(out); CGImageRelease(image); CGContextRelease(canvas); CGColorSpaceRelease(space);
    uint32_t w=0,h=0;
    size_t size=EL_WIDTH*EL_HEIGHT*4;
    uint8_t *bgra=calloc(1,size);
    assert(bgra);
    assert(!el_camera_decode(data.bytes,data.length,bgra,size-1,&w,&h));
    assert(!el_camera_decode(data.bytes,3,bgra,size,&w,&h));
    assert(!el_camera_decode(data.bytes,4*1024*1024+1,bgra,size,&w,&h));
    assert(el_camera_decode(data.bytes,data.length,bgra,size,&w,&h) && w==48 && h==32);
    assert(bgra[2]>225 && bgra[0]<30);
    assert(bgra[(w*h-1)*4]>225 && bgra[(w*h-1)*4+2]<30);
    free(bgra);
}

int main(void) {
    @autoreleasepool {
        assert(el_camera_setup()==-1 && !el_camera_connect());
        assert(el_camera_demand(NULL)<0);
        checkProvider();
        checkJPEG();
        ELConnection c={0};
        c.pool=ELPool();
        assert(c.pool);
        assert(!CMSimpleQueueCreate(NULL,2,&c.queue));
        uint8_t *bytes=calloc(1,EL_NV12);
        assert(bytes);
        memset(bytes,111,EL_NV12);
        assert(!el_camera_push(&c,bytes,EL_NV12-1));
        for (size_t i=0;i<60;i++) {
            assert(el_camera_push(&c,bytes,EL_NV12));
            assert(el_camera_push(&c,NULL,0));
            assert(el_camera_push(&c,bytes,EL_NV12));
            assert(CMSimpleQueueGetCount(c.queue)==2);
            for (size_t j=0;j<2;j++) {
                CMSampleBufferRef s=(CMSampleBufferRef)CMSimpleQueueDequeue(c.queue);
                assert(s && CMTIME_IS_NUMERIC(CMSampleBufferGetPresentationTimeStamp(s)));
                assert(CMSampleBufferGetNumSamples(s)==1);
                CVPixelBufferRef p=CMSampleBufferGetImageBuffer(s);
                assert(ELValid(p) && CVPixelBufferGetIOSurface(p));
                assert(!CVPixelBufferLockBaseAddress(p,kCVPixelBufferLock_ReadOnly));
                assert(*(uint8_t*)CVPixelBufferGetBaseAddressOfPlane(p,0)==(j?16:111));
                CVPixelBufferUnlockBaseAddress(p,kCVPixelBufferLock_ReadOnly);
                CFRelease(s);
            }
        }
        free(bytes);
        CFRelease(c.queue);
        CVPixelBufferPoolRelease(c.pool);
        puts("Agent camera client passed. Unsigned setup and foreign providers rejected, JPEG orientation, bounded queue and black reset.");
    }
    return 0;
}
