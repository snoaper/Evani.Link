// The session belongs to the camera capture thread. Only the newest pixel
// buffer crosses from the serial delegate queue. Never capture audio here.
#import <AVFoundation/AVFoundation.h>
#import <CoreAudio/AudioHardwareBase.h>
#import <CoreVideo/CoreVideo.h>
#include <stdbool.h>

// Only a local owner action can request access. Merely receiving a camera or
// microphone connection always uses the non-interactive check.
int evani_media_access(bool video, bool request) {
    @autoreleasepool {
        AVMediaType type = video ? AVMediaTypeVideo : AVMediaTypeAudio;
        AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:type];
        if (status == AVAuthorizationStatusAuthorized) return 1;
        if (status != AVAuthorizationStatusNotDetermined || !request) return 0;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [AVCaptureDevice requestAccessForMediaType:type completionHandler:^(BOOL granted) {
            (void)granted;
            dispatch_semaphore_signal(done);
        }];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 90 * NSEC_PER_SEC))) return -1;
        return [AVCaptureDevice authorizationStatusForMediaType:type] == AVAuthorizationStatusAuthorized;
    }
}

static AVCaptureDevice *physicalCamera(void) {
    AVCaptureDeviceDiscoverySession *discovery = [AVCaptureDeviceDiscoverySession
        discoverySessionWithDeviceTypes:@[AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternal]
        mediaType:AVMediaTypeVideo position:AVCaptureDevicePositionUnspecified];
    AVCaptureDevice *preferred = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    AVCaptureDevice *first = nil;
    for (AVCaptureDevice *device in discovery.devices) {
        if (!device.connected || device.suspended) continue;
        // An OBS or other software output must never feed back into the link.
        if (![device.deviceType isEqual:AVCaptureDeviceTypeBuiltInWideAngleCamera] &&
            device.transportType != kAudioDeviceTransportTypeUSB &&
            device.transportType != kAudioDeviceTransportTypeThunderbolt &&
            device.transportType != kAudioDeviceTransportTypeBuiltIn) continue;
        if ([device.uniqueID isEqualToString:preferred.uniqueID]) return device;
        if (!first) first = device;
    }
    return first;
}

@interface EvaniCamera : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate> {
    CVPixelBufferRef latest;
    NSCondition *ready;
}
@property(nonatomic, strong) AVCaptureSession *session;
@property(nonatomic, strong) AVCaptureVideoDataOutput *output;
- (void)acceptSample:(CMSampleBufferRef)sample;
- (CVPixelBufferRef)nextFrame CF_RETURNS_RETAINED;
@end

@implementation EvaniCamera
- (instancetype)init {
    if ((self = [super init])) ready = [NSCondition new];
    return self;
}
- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample
       fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    [self acceptSample:sample];
}
- (void)acceptSample:(CMSampleBufferRef)sample {
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image || CVPixelBufferGetPixelFormatType(image) != kCVPixelFormatType_32BGRA) return;
    [ready lock];
    if (latest) CVPixelBufferRelease(latest);
    latest = CVPixelBufferRetain(image);
    [ready signal];
    [ready unlock];
}
- (CVPixelBufferRef)nextFrame {
    [ready lock];
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:2.5];
    while (!latest && [ready waitUntilDate:deadline]) {}
    CVPixelBufferRef result = latest;
    latest = NULL;
    [ready unlock];
    return result;
}
- (void)dealloc {
    if (latest) CVPixelBufferRelease(latest);
}
@end

void *evani_camera_open(int *error) {
    @autoreleasepool {
        *error = 1;
        if (!evani_media_access(true, false)) return NULL;
        *error = 2;
        AVCaptureDevice *device = physicalCamera();
        if (!device) return NULL;
        *error = 3;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:nil];
        if (!input) return NULL;
        EvaniCamera *camera = [EvaniCamera new];
        AVCaptureSession *session = [AVCaptureSession new];
        camera.session = session;
        if (![session canAddInput:input]) return NULL;
        [session addInput:input];
        if ([session canSetSessionPreset:AVCaptureSessionPreset1280x720]) {
            session.sessionPreset = AVCaptureSessionPreset1280x720;
        } else if ([session canSetSessionPreset:AVCaptureSessionPreset640x480]) {
            session.sessionPreset = AVCaptureSessionPreset640x480;
        } else {
            *error = 4;
            return NULL;
        }
        AVCaptureVideoDataOutput *output = [AVCaptureVideoDataOutput new];
        camera.output = output;
        output.alwaysDiscardsLateVideoFrames = YES;
        output.videoSettings = @{(id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA)};
        if (![session canAddOutput:output]) return NULL;
        [session addOutput:output];
        [output setSampleBufferDelegate:camera queue:dispatch_queue_create("app.evani.link.video", DISPATCH_QUEUE_SERIAL)];
        [session startRunning];
        if (!session.isRunning) {
            [output setSampleBufferDelegate:nil queue:NULL];
            return NULL;
        }
        *error = 0;
        return (__bridge_retained void *)camera;
    }
}

bool evani_camera_read(void *handle, uint8_t *dst, size_t capacity, uint32_t *width, uint32_t *height) {
    @autoreleasepool {
        EvaniCamera *camera = (__bridge EvaniCamera *)handle;
        CVPixelBufferRef buffer = [camera nextFrame];
        if (!buffer) return false;
        bool ok = false;
        if (CVPixelBufferLockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess) {
            const size_t w = CVPixelBufferGetWidth(buffer), h = CVPixelBufferGetHeight(buffer);
            const size_t stride = CVPixelBufferGetBytesPerRow(buffer);
            const uint8_t *source = CVPixelBufferGetBaseAddress(buffer);
            if (source && w && h && w <= 1280 && h <= 720 && stride >= w * 4 &&
                w * 4 * h <= capacity && !CVPixelBufferIsPlanar(buffer)) {
                for (size_t y = 0; y < h; ++y) memcpy(dst + y * w * 4, source + y * stride, w * 4);
                *width = (uint32_t)w;
                *height = (uint32_t)h;
                ok = true;
            }
            CVPixelBufferUnlockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly);
        }
        CVPixelBufferRelease(buffer);
        return ok;
    }
}

void evani_camera_close(void *handle) {
    @autoreleasepool {
        EvaniCamera *camera = (__bridge_transfer EvaniCamera *)handle;
        [camera.output setSampleBufferDelegate:nil queue:NULL];
        [camera.session stopRunning];
    }
}
