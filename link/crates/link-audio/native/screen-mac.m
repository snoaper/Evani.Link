// ScreenCaptureKit audio output only. No microphone or video output is added.
// The ring owns all samples. No callback holds a pointer into Rust.
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreAudio/CoreAudioTypes.h>
#import <os/lock.h>
#import <stdatomic.h>

enum { kRing = 5760, kBlock = 960 };

@interface EVComputerSound : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    os_unfair_lock lock;
    _Atomic(bool) failed;
    float samples[kRing][2];
    size_t cursor, pending;
    bool skipped;
}
@property(nonatomic,strong) SCStream *stream;
- (void)append:(const AudioBufferList *)list frames:(size_t)count;
@end

@implementation EVComputerSound
- (void)append:(const AudioBufferList *)list frames:(size_t)count {
    if (!count || count > 48000 || !list) return;
    const bool planar = list->mNumberBuffers == 2;
    if (!planar && list->mNumberBuffers != 1) return;
    unsigned stride = planar ? 1 : 2;
    for (unsigned i = 0; i < list->mNumberBuffers; ++i) {
        const AudioBuffer *b = &list->mBuffers[i];
        if (!b->mData || b->mNumberChannels != stride ||
            b->mDataByteSize < count * stride * sizeof(float)) return;
    }
    const float *left = list->mBuffers[0].mData;
    const float *right = planar ? list->mBuffers[1].mData : left + 1;
    os_unfair_lock_lock(&lock);
    for (size_t i = 0; i < count; ++i) {
        if (pending == kRing) {
            cursor = (cursor + 1) % kRing;
            --pending;
            skipped = true;
        }
        size_t at = (cursor + pending) % kRing;
        samples[at][0] = left[i * stride];
        samples[at][1] = right[i * stride];
        ++pending;
    }
    os_unfair_lock_unlock(&lock);
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeAudio || !CMSampleBufferDataIsReady(sample)) return;
    CMAudioFormatDescriptionRef desc = CMSampleBufferGetFormatDescription(sample);
    const AudioStreamBasicDescription *fmt = desc ? CMAudioFormatDescriptionGetStreamBasicDescription(desc) : NULL;
    if (!fmt || fmt->mFormatID != kAudioFormatLinearPCM ||
        !(fmt->mFormatFlags & kAudioFormatFlagIsFloat) || fmt->mBitsPerChannel != 32 ||
        fmt->mChannelsPerFrame != 2 || fmt->mSampleRate != 48000) {
        atomic_store(&failed,true);
        return;
    }
    struct { AudioBufferList list; AudioBuffer second; } layout = {0};
    CMBlockBufferRef retained = NULL;
    OSStatus rc = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sample, NULL, &layout.list, sizeof(layout), NULL, NULL,
        kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, &retained);
    if (!rc) [self append:&layout.list frames:(size_t)CMSampleBufferGetNumSamples(sample)];
    else atomic_store(&failed,true);
    if (retained) CFRelease(retained);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    atomic_store(&failed,true);
}
@end

static void endCapture(EVComputerSound *sink) {
    SCStream *stream = sink.stream;
    sink.stream = nil;
    [stream removeStreamOutput:sink type:SCStreamOutputTypeAudio error:NULL];
    [stream stopCaptureWithCompletionHandler:nil];
}

void *evani_sound_start(void) {
    @autoreleasepool {
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        __block SCShareableContent *content = nil;
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES
             onScreenWindowsOnly:YES completionHandler:^(SCShareableContent *value, NSError *error) {
                content = error ? nil : value;
                dispatch_semaphore_signal(ready);
             }];
        if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC))) return NULL;
        SCDisplay *display = content.displays.firstObject;
        if (!display) return NULL;
        NSMutableArray *exclude = [NSMutableArray array];
        for (SCRunningApplication *app in content.applications) {
            if ([app.bundleIdentifier isEqualToString:@"app.evani.link"]) [exclude addObject:app];
        }
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display
               excludingApplications:exclude exceptingWindows:@[]];
        SCStreamConfiguration *config = [SCStreamConfiguration new];
        config.capturesAudio = YES;
        config.excludesCurrentProcessAudio = YES;
        config.sampleRate = 48000;
        config.channelCount = 2;
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150000
        if (@available(macOS 15.0, *)) config.captureMicrophone = NO;
#endif
        EVComputerSound *sink = [EVComputerSound new];
        atomic_init(&sink->failed,false);
        sink.stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:sink];
        dispatch_queue_t queue = dispatch_queue_create("app.evani.link.computer-sound", DISPATCH_QUEUE_SERIAL);
        if (![sink.stream addStreamOutput:sink type:SCStreamOutputTypeAudio
                 sampleHandlerQueue:queue error:NULL]) return NULL;
        dispatch_semaphore_t started = dispatch_semaphore_create(0);
        [sink.stream startCaptureWithCompletionHandler:^(NSError *err) {
            if (err) atomic_store(&sink->failed,true);
            dispatch_semaphore_signal(started);
        }];
        if (dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC))
            || atomic_load(&sink->failed)) {
            endCapture(sink);
            return NULL;
        }
        return (__bridge_retained void *)sink;
    }
}

// -1 stopped, 0 waiting, 1 complete block, 2 complete block following a gap.
int evani_sound_read(void *ptr, float *interleaved) {
    EVComputerSound *sink = (__bridge EVComputerSound *)ptr;
    if (atomic_load(&sink->failed)) return -1;
    int result = 0;
    os_unfair_lock_lock(&sink->lock);
    if (sink->pending >= kBlock) {
        result = sink->skipped ? 2 : 1;
        sink->skipped = false;
        for (size_t i = 0; i < kBlock; ++i) {
            memcpy(interleaved + 2*i, sink->samples[sink->cursor], 2*sizeof(float));
            sink->cursor = (sink->cursor + 1) % kRing;
        }
        sink->pending -= kBlock;
    }
    os_unfair_lock_unlock(&sink->lock);
    return result;
}

void evani_sound_stop(void *ptr) {
    @autoreleasepool {
        EVComputerSound *sink = (__bridge_transfer EVComputerSound *)ptr;
        endCapture(sink);
    }
}
