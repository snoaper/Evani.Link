// Exercise the real delegate and pixel copy with generated sample buffers.
// This test never discovers a camera, requests access or starts a session.
#import "../crates/link-screen/src/capture/mac_camera.m"
#include <assert.h>

static void sendFrame(EvaniCamera *camera, size_t width, size_t height, uint8_t seed) {
    CVPixelBufferRef pixels = NULL;
    assert(CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_32BGRA, NULL, &pixels) == kCVReturnSuccess);
    assert(CVPixelBufferLockBaseAddress(pixels, 0) == kCVReturnSuccess);
    size_t pitch = CVPixelBufferGetBytesPerRow(pixels);
    uint8_t *base = CVPixelBufferGetBaseAddress(pixels);
    for (size_t y = 0; y < height; ++y) {
        memset(base + y * pitch, 0xff, pitch);
        memset(base + y * pitch, seed + y, width * 4);
    }
    CVPixelBufferUnlockBaseAddress(pixels, 0);
    CMVideoFormatDescriptionRef format = NULL;
    assert(CMVideoFormatDescriptionCreateForImageBuffer(NULL, pixels, &format) == noErr);
    CMSampleBufferRef sample = NULL;
    CMSampleTimingInfo timing = { CMTimeMake(1, 30), kCMTimeZero, kCMTimeInvalid };
    assert(CMSampleBufferCreateReadyWithImageBuffer(NULL, pixels, format, &timing, &sample) == noErr);
    [camera acceptSample:sample];
    CFRelease(sample);
    CFRelease(format);
    CVPixelBufferRelease(pixels);
}

int main(void) {
    @autoreleasepool {
        EvaniCamera *camera = [EvaniCamera new];
        void *owned = (__bridge_retained void *)camera;
        uint8_t out[7 * 4 * 3 + 16];
        memset(out, 0xa5, sizeof(out));
        uint32_t width = 0, height = 0;
        sendFrame(camera, 7, 3, 10);
        sendFrame(camera, 7, 3, 20);
        assert(evani_camera_read(owned, out, sizeof(out), &width, &height));
        assert(width == 7 && height == 3);
        for (size_t n = 0; n < sizeof(out); ++n)
            assert(out[n] == (n < 84 ? 20 + n / 28 : 0xa5));
        sendFrame(camera, 7, 3, 50);
        assert(!evani_camera_read(owned, out, 83, &width, &height));
        sendFrame(camera, 1282, 2, 60);
        assert(!evani_camera_read(owned, out, sizeof(out), &width, &height));
        assert(out[0] == 20 && out[84] == 0xa5);
        sendFrame(camera, 7, 3, 90);
        camera = nil;
        evani_camera_close(owned);
        puts("Mac camera bridge verified using generated BGRA frames.");
    }
}
