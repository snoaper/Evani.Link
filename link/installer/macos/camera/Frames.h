// The camera has a fixed identity on this Mac. A paired computer's name
// never becomes an OS device identifier or a filename.
#pragma once
#import <Foundation/Foundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreMediaIO/CoreMediaIO.h>
#import <CoreMediaIO/CMIOExtension.h>
#import <CoreVideo/CoreVideo.h>
#import <Security/Security.h>

#define EL_DEVICE_UID @"ADF0550C-7160-46F2-ADF6-55667391D6A9"
#define EL_SOURCE_UID @"8EBFAD89-B17C-4341-B69C-CDC3D3FFB627"
#define EL_SINK_UID @"E508D9C0-C622-42FE-93CD-05580921CF22"
#define EL_BUNDLE @"app.evani.link.camera"
#define EL_NAME @"Evani.Link Camera"
#define EL_AGENT @"app.evani.link.evani-link-agent"
#define EL_REQUEST @"4cc_elrq_glob_0000"
#define EL_PROPERTY 'elrq'
#define EL_IDLE @"EvaniCam1-idle"
#define EL_REQUESTED @"EvaniCam1-open"
#define EL_WIDTH 1280u
#define EL_HEIGHT 720u
#define EL_NV12 (EL_WIDTH * EL_HEIGHT * 3 / 2)
#define EL_FORMAT kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

static inline CMTime ELPeriod(void) { return CMTimeMake(1, 30); }
static inline CMTime ELNow(void) { return CMClockGetTime(CMClockGetHostTimeClock()); }
static inline uint64_t ELNs(CMTime t) {
    return (uint64_t)CMTimeConvertScale(t, NSEC_PER_SEC, kCMTimeRoundingMethod_Default).value;
}
static inline CMVideoFormatDescriptionRef ELDescription(void) {
    CMVideoFormatDescriptionRef desc = NULL;
    if (CMVideoFormatDescriptionCreate(NULL, EL_FORMAT, EL_WIDTH, EL_HEIGHT, NULL, &desc)) return NULL;
    return desc;
}
static inline BOOL ELValid(CVPixelBufferRef image) {
    return image && CVPixelBufferGetPixelFormatType(image) == EL_FORMAT &&
        CVPixelBufferGetWidth(image) == EL_WIDTH && CVPixelBufferGetHeight(image) == EL_HEIGHT &&
        CVPixelBufferGetPlaneCount(image) == 2 &&
        CVPixelBufferGetWidthOfPlane(image, 0) == EL_WIDTH && CVPixelBufferGetHeightOfPlane(image, 0) == EL_HEIGHT &&
        CVPixelBufferGetWidthOfPlane(image, 1) == EL_WIDTH/2 && CVPixelBufferGetHeightOfPlane(image, 1) == EL_HEIGHT/2 &&
        CVPixelBufferGetBytesPerRowOfPlane(image, 0) >= EL_WIDTH && CVPixelBufferGetBytesPerRowOfPlane(image, 1) >= EL_WIDTH;
}
// Keep transport memory bounded even if another app stops draining frames.
static inline CVPixelBufferPoolRef ELPool(void) {
    NSDictionary *attrs = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(EL_FORMAT),
        (__bridge NSString *)kCVPixelBufferWidthKey: @(EL_WIDTH),
        (__bridge NSString *)kCVPixelBufferHeightKey: @(EL_HEIGHT),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
    CVPixelBufferPoolRef pool = NULL;
    if (CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)attrs, &pool)) return NULL;
    return pool;
}
// Copy a validated frame or generate studio-range black. Scrub padding too.
static inline CVPixelBufferRef ELPixels(CVPixelBufferPoolRef pool, const uint8_t *bytes, size_t length) {
    if (!pool || (bytes ? length != EL_NV12 : length != 0)) return NULL;
    NSDictionary *limit = @{(__bridge NSString *)kCVPixelBufferPoolAllocationThresholdKey: @6};
    CVPixelBufferRef image = NULL;
    if (CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(NULL, pool, (__bridge CFDictionaryRef)limit, &image)) return NULL;
    if (!ELValid(image) || CVPixelBufferLockBaseAddress(image, 0)) {
        CVPixelBufferRelease(image);
        return NULL;
    }
    BOOL ok = YES;
    for (size_t plane = 0; plane < 2; ++plane) {
        uint8_t *out = CVPixelBufferGetBaseAddressOfPlane(image, plane);
        size_t stride = CVPixelBufferGetBytesPerRowOfPlane(image, plane);
        if (!out) { ok = NO; break; }
        for (size_t row = 0; row < EL_HEIGHT / (plane + 1); ++row) {
            memset(out, plane ? 128 : 16, stride);
            if (bytes) {
                memcpy(out, bytes, EL_WIDTH);
                bytes += EL_WIDTH;
            }
            out += stride;
        }
    }
    CVPixelBufferUnlockBaseAddress(image, 0);
    if (!ok) { CVPixelBufferRelease(image); return NULL; }
    CVBufferSetAttachment(image, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_601_4, kCVAttachmentMode_ShouldPropagate);
    return image;
}
static inline CMSampleBufferRef ELSample(CVPixelBufferRef image, CMTime pts) {
    if (!ELValid(image) || !CMTIME_IS_NUMERIC(pts)) return NULL;
    CMVideoFormatDescriptionRef desc = NULL;
    if (CMVideoFormatDescriptionCreateForImageBuffer(NULL, image, &desc)) return NULL;
    CMSampleTimingInfo timing = {ELPeriod(), pts, kCMTimeInvalid};
    CMSampleBufferRef sample = NULL;
    OSStatus error = CMSampleBufferCreateReadyWithImageBuffer(NULL, image, desc, &timing, &sample);
    CFRelease(desc);
    return error ? NULL : sample;
}
