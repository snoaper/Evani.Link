// No service registration, physical hardware, real sources or signing changes.
#define EL_CAMERA_TEST 1
#import "Camera.m"
#include <assert.h>

int main(void) {
    @autoreleasepool {
        ELProvider *service = [ELProvider new];
        ELDevice *d = service.camera;
        assert(d && service.provider.devices.count == 1 && d.device.streams.count == 2);
        assert(d.source.stream.direction == CMIOExtensionStreamDirectionSource);
        assert(d.sink.stream.direction == CMIOExtensionStreamDirectionSink);
        assert(d.source.formats.count == 1 && d.sink.formats.count == 1);
        assert(!ELSourceAgent(nil));
        assert([d.sink.demand.value isEqual:EL_IDLE]);
        assert(!d.writer && !d.readers);
        CMIOExtensionStreamProperties *props = [d.sink streamPropertiesForProperties:d.sink.availableProperties error:NULL];
        assert(props.sinkBuffersRequiredForStartup.intValue == 1 && props.sinkBufferQueueSize.intValue == 2);
        props.activeFormatIndex = @1;
        assert(![d.sink setStreamProperties:props error:NULL]);
        assert(![d.sink startStreamAndReturnError:NULL]);
        CVPixelBufferPoolRef pool = ELPool();
        assert(pool);
        uint8_t *bytes = calloc(1,EL_NV12);
        assert(bytes);
        for (size_t i = 0; i < EL_WIDTH*EL_HEIGHT; ++i) bytes[i] = 129;
        memset(bytes+EL_WIDTH*EL_HEIGHT,85,EL_WIDTH*EL_HEIGHT/2);
        assert(!ELPixels(pool,bytes,EL_NV12-1) && !ELPixels(pool,NULL,12));
        CVPixelBufferRef image = ELPixels(pool,bytes,EL_NV12);
        free(bytes);
        assert(ELValid(image));
        assert(!CVPixelBufferLockBaseAddress(image,kCVPixelBufferLock_ReadOnly));
        assert(*(uint8_t *)CVPixelBufferGetBaseAddressOfPlane(image,0) == 129);
        assert(*(uint8_t *)CVPixelBufferGetBaseAddressOfPlane(image,1) == 85);
        CVPixelBufferUnlockBaseAddress(image,kCVPixelBufferLock_ReadOnly);
        assert(!CVPixelBufferLockBaseAddress(d.black,kCVPixelBufferLock_ReadOnly));
        assert(*(uint8_t *)CVPixelBufferGetBaseAddressOfPlane(d.black,0) == 16);
        assert(*(uint8_t *)CVPixelBufferGetBaseAddressOfPlane(d.black,1) == 128);
        CVPixelBufferUnlockBaseAddress(d.black,kCVPixelBufferLock_ReadOnly);
        CMTime t = CMTimeMake(10,1);
        CMSampleBufferRef frame=ELSample(image,t);
        assert(frame);
        assert(![d take:frame now:t]);
        [d begin];
        [d begin];
        assert(d.readers == 2 && [d.sink.demand.value isEqual:EL_REQUESTED]);
        d.openedAt = CMTimeMake(9,1);
        assert(![d take:frame now:CMTimeMake(8,1)]);
        assert([d take:frame now:t]);
        assert([d imageAt:t] == image);
        assert(![d take:frame now:t]);
        [d end];
        assert(d.readers == 1 && [d imageAt:CMTimeMake(10249,1000)] == image);
        assert([d imageAt:CMTimeMake(10250,1000)] == d.black);
        assert(!d.pixels);
        [d end];
        assert(!d.readers && !d.timer && !d.pixels && !d.pending);
        [d begin];
        d.openedAt = CMTimeMake(10001,1000);
        assert(![d take:frame now:CMTimeMake(10100,1000)]);
        [d end]; [d end];
        assert(!d.readers && [d.sink.demand.value isEqual:EL_IDLE]);
        CFRelease(frame);
        CVPixelBufferRelease(image);
        CVPixelBufferPoolRelease(pool);
        puts("Camera extension model passed. Two readers, NV12 planes, old session rejection and 250 ms black timeout.");
    }
    return 0;
}
