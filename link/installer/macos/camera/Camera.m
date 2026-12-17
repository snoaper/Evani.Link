// Evani.Link camera extension. A call app reads the source stream. Only the
// matching signed agent can write the sink stream. There is no network,
// file access, physical camera API or application control in this process.
#import "Identity.h"
#import <CoreAudio/CoreAudio.h>

@class ELDevice;
@interface ELStream : NSObject <CMIOExtensionStreamSource>
@property(nonatomic, weak) ELDevice *owner;
@property(nonatomic, strong) CMIOExtensionStream *stream;
@property(nonatomic, strong) CMIOExtensionStreamFormat *format;
@property(nonatomic) BOOL sink;
- (instancetype)initWithDevice:(ELDevice *)device sink:(BOOL)sink;
- (CMIOExtensionPropertyState *)demand;
@end

@interface ELDevice : NSObject <CMIOExtensionDeviceSource>
@property(nonatomic, strong) CMIOExtensionDevice *device;
@property(nonatomic, strong) ELStream *source;
@property(nonatomic, strong) ELStream *sink;
@property(nonatomic, strong) dispatch_source_t timer;
@property(nonatomic) NSUInteger readers;
@property(nonatomic, strong) CMIOExtensionClient *writer;
@property(nonatomic) NSUInteger epoch;
@property(nonatomic) BOOL pending;
@property(nonatomic) CMTime openedAt;
@property(nonatomic) CMTime latest;
@property(nonatomic) CVPixelBufferRef pixels;
@property(nonatomic) CVPixelBufferRef black;
@property(nonatomic) BOOL interrupted;
- (void)reset;
- (void)begin;
- (void)end;
- (void)disconnect:(CMIOExtensionClient *)client;
- (BOOL)take:(CMSampleBufferRef)sample now:(CMTime)now;
- (CVPixelBufferRef)imageAt:(CMTime)now;
@end

static BOOL ELReject(NSError **error) {
    if (error) *error = [NSError errorWithDomain:NSCocoaErrorDomain code:NSFeatureUnsupportedError userInfo:nil];
    return NO;
}

@implementation ELStream
- (instancetype)initWithDevice:(ELDevice *)device sink:(BOOL)sink {
    if (!(self = [super init])) return nil;
    _owner = device;
    _sink = sink;
    CMVideoFormatDescriptionRef desc = ELDescription();
    if (!desc) return nil;
    _format = [CMIOExtensionStreamFormat streamFormatWithFormatDescription:desc
        maxFrameDuration:ELPeriod() minFrameDuration:ELPeriod() validFrameDurations:nil];
    CFRelease(desc);
    NSUUID *uid = [[NSUUID alloc] initWithUUIDString:sink ? EL_SINK_UID : EL_SOURCE_UID];
    _stream = [CMIOExtensionStream streamWithLocalizedName:sink ? @"Evani.Link Video Input" : EL_NAME
        streamID:uid direction:sink ? CMIOExtensionStreamDirectionSink : CMIOExtensionStreamDirectionSource
        clockType:CMIOExtensionStreamClockTypeHostTime source:self];
    return _stream && _format ? self : nil;
}
- (NSArray *)formats { return @[self.format]; }
- (NSSet *)availableProperties {
    NSMutableSet *s = [NSMutableSet setWithObjects:CMIOExtensionPropertyStreamActiveFormatIndex,
        CMIOExtensionPropertyStreamFrameDuration, nil];
    if (self.sink) [s addObjectsFromArray:@[CMIOExtensionPropertyStreamSinkBufferQueueSize,
        CMIOExtensionPropertyStreamSinkBuffersRequiredForStartup, EL_REQUEST]];
    return s;
}
- (CMIOExtensionPropertyState *)demand {
    return [CMIOExtensionPropertyState propertyStateWithValue:self.owner.readers ? EL_REQUESTED : EL_IDLE
        attributes:CMIOExtensionPropertyAttributes.readOnlyPropertyAttribute];
}
- (CMIOExtensionStreamProperties *)streamPropertiesForProperties:(NSSet *)keys error:(NSError **)error {
    CMIOExtensionStreamProperties *props = [CMIOExtensionStreamProperties streamPropertiesWithDictionary:@{}];
    if ([keys containsObject:CMIOExtensionPropertyStreamActiveFormatIndex]) props.activeFormatIndex = @0;
    if ([keys containsObject:CMIOExtensionPropertyStreamFrameDuration])
        props.frameDuration = CFBridgingRelease(CMTimeCopyAsDictionary(ELPeriod(), NULL));
    if (self.sink) {
        if ([keys containsObject:CMIOExtensionPropertyStreamSinkBufferQueueSize]) props.sinkBufferQueueSize = @2;
        if ([keys containsObject:CMIOExtensionPropertyStreamSinkBuffersRequiredForStartup]) props.sinkBuffersRequiredForStartup = @1;
        if ([keys containsObject:EL_REQUEST]) [props setPropertyState:self.demand forProperty:EL_REQUEST];
    }
    return props;
}
- (BOOL)setStreamProperties:(CMIOExtensionStreamProperties *)props error:(NSError **)error {
    if (props.activeFormatIndex && ![props.activeFormatIndex isEqual:@0]) return ELReject(error);
    if (props.frameDuration && CMTimeCompare(CMTimeMakeFromDictionary((__bridge CFDictionaryRef)props.frameDuration), ELPeriod()))
        return ELReject(error);
    for (NSString *key in props.propertiesDictionary)
        if (![key isEqual:CMIOExtensionPropertyStreamActiveFormatIndex] && ![key isEqual:CMIOExtensionPropertyStreamFrameDuration])
            return ELReject(error);
    return YES;
}
- (BOOL)authorizedToStartStreamForClient:(CMIOExtensionClient *)client {
    if (!self.sink) return YES; // Apple controls camera access for readers.
    if (!ELSourceAgent(client) || !self.owner.readers) return NO;
    if (self.owner.writer && ![self.owner.writer.clientID isEqual:client.clientID]) return NO;
    self.owner.writer = client;
    return YES;
}
- (BOOL)startStreamAndReturnError:(NSError **)error {
    if (self.sink) return self.owner.writer ? YES : ELReject(error);
    [self.owner begin];
    return YES;
}
- (BOOL)stopStreamAndReturnError:(NSError **)error {
    if (self.sink) { self.owner.writer = nil; [self.owner reset]; }
    else [self.owner end];
    return YES;
}
@end

// A producer and the host clock use the same timeline on this Mac. Do not
// expose an earlier call's last picture to a new reader.
static BOOL ELFresh(CMTime pts, CMTime opened, CMTime now) {
    if (!CMTIME_IS_NUMERIC(pts) || !CMTIME_IS_NUMERIC(opened) || !CMTIME_IS_NUMERIC(now)) return NO;
    if (CMTimeCompare(pts, opened) < 0 || CMTimeCompare(pts, now) > 0) return NO;
    return CMTimeCompare(CMTimeSubtract(now, pts), CMTimeMake(250, 1000)) < 0;
}

@implementation ELDevice
- (instancetype)init {
    if (!(self = [super init])) return nil;
    _device = [CMIOExtensionDevice deviceWithLocalizedName:EL_NAME
        deviceID:[[NSUUID alloc] initWithUUIDString:EL_DEVICE_UID] legacyDeviceID:nil source:self];
    _source = [[ELStream alloc] initWithDevice:self sink:NO];
    _sink = [[ELStream alloc] initWithDevice:self sink:YES];
    CVPixelBufferPoolRef pool = ELPool();
    if (!pool) return nil;
    _black = ELPixels(pool, NULL, 0);
    CVPixelBufferPoolRelease(pool);
    if (!_black || !_source || !_sink || ![_device addStream:_source.stream error:NULL] ||
        ![_device addStream:_sink.stream error:NULL]) return nil;
    return self;
}
- (void)dealloc {
    if (_timer) dispatch_source_cancel(_timer);
    CVPixelBufferRelease(_black);
    CVPixelBufferRelease(_pixels);
}
- (NSSet *)availableProperties {
    return [NSSet setWithObjects:CMIOExtensionPropertyDeviceModel, CMIOExtensionPropertyDeviceTransportType, nil];
}
- (CMIOExtensionDeviceProperties *)devicePropertiesForProperties:(NSSet *)keys error:(NSError **)error {
    CMIOExtensionDeviceProperties *props = [CMIOExtensionDeviceProperties devicePropertiesWithDictionary:@{}];
    if ([keys containsObject:CMIOExtensionPropertyDeviceModel]) props.model = EL_NAME;
    if ([keys containsObject:CMIOExtensionPropertyDeviceTransportType]) props.transportType = @(kAudioDeviceTransportTypeVirtual);
    return props;
}
- (BOOL)setDeviceProperties:(CMIOExtensionDeviceProperties *)props error:(NSError **)error {
    return props.propertiesDictionary.count == 0 || ELReject(error);
}
- (void)reset {
    ++_epoch;
    _pending = NO;
    _latest = kCMTimeInvalid;
    CVPixelBufferRelease(_pixels);
    _pixels = NULL;
    _interrupted = YES;
}
- (void)disconnect:(CMIOExtensionClient *)client {
    if ([_writer.clientID isEqual:client.clientID]) { _writer = nil; [self reset]; }
}
- (BOOL)take:(CMSampleBufferRef)sample now:(CMTime)now {
    if (!_readers || !sample || !CMSampleBufferDataIsReady(sample) || CMSampleBufferGetNumSamples(sample) != 1) return NO;
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    if (!ELValid(image) || !ELFresh(pts, _openedAt, now) ||
        (CMTIME_IS_NUMERIC(_latest) && CMTimeCompare(pts, _latest) <= 0)) return NO;
    CVPixelBufferRetain(image);
    CVPixelBufferRelease(_pixels);
    _pixels = image;
    _latest = pts;
    return YES;
}
- (CVPixelBufferRef)imageAt:(CMTime)now {
    if (_readers && _pixels && ELFresh(_latest, _openedAt, now)) return _pixels;
    CVPixelBufferRelease(_pixels);
    _pixels = NULL;
    return _black;
}
- (void)pull {
    if (!_writer || !_readers || _pending) return;
    _pending = YES;
    const NSUInteger epoch = _epoch;
    __weak ELDevice *weak = self;
    [_sink.stream consumeSampleBufferFromClient:_writer completionHandler:
        ^(CMSampleBufferRef sample, uint64_t number, CMIOExtensionStreamDiscontinuityFlags flags, BOOL more, NSError *error) {
            if (sample) CFRetain(sample);
            dispatch_async(dispatch_get_main_queue(), ^{
                ELDevice *device = weak;
                if (device && device.epoch == epoch) {
                    device.pending = NO;
                    CMTime now = ELNow();
                    if (error || (sample && ![device take:sample now:now])) {
                        CVPixelBufferRelease(device.pixels);
                        device.pixels = NULL;
                        device.interrupted = YES;
                    }
                    if (sample) {
                        [device.sink.stream notifyScheduledOutputChanged:[CMIOExtensionScheduledOutput
                            scheduledOutputWithSequenceNumber:number hostTimeInNanoseconds:ELNs(now)]];
                    }
                    if (!error && sample && more) [device pull];
                }
                if (sample) CFRelease(sample);
            });
        }];
}
- (void)tick {
    if (!_readers) return;
    [self pull];
    CMTime now = ELNow();
    CVPixelBufferRef image = [self imageAt:now];
    CMSampleBufferRef sample = ELSample(image, now);
    if (!sample) return;
    [_source.stream sendSampleBuffer:sample
        discontinuity:_interrupted ? CMIOExtensionStreamDiscontinuityFlagUnknown : CMIOExtensionStreamDiscontinuityFlagNone
        hostTimeInNanoseconds:ELNs(now)];
    _interrupted = NO;
    CFRelease(sample);
}
- (void)begin {
    if (_readers++ != 0) return;
    [self reset];
    _openedAt = ELNow();
    [_sink.stream notifyPropertiesChanged:@{EL_REQUEST:_sink.demand}];
    _timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    __weak ELDevice *weak = self;
    dispatch_source_set_event_handler(_timer, ^{ @autoreleasepool { [weak tick]; } });
    dispatch_source_set_timer(_timer, DISPATCH_TIME_NOW, NSEC_PER_SEC / 30, NSEC_PER_MSEC);
    dispatch_resume(_timer);
}
- (void)end {
    if (!_readers || --_readers) return;
    dispatch_source_cancel(_timer);
    _timer = nil;
    [self reset];
    [_sink.stream notifyPropertiesChanged:@{EL_REQUEST:_sink.demand}];
}
@end

@interface ELProvider : NSObject <CMIOExtensionProviderSource>
@property(nonatomic,strong) CMIOExtensionProvider *provider;
@property(nonatomic,strong) ELDevice *camera;
@end

@implementation ELProvider
- (instancetype)init {
    if (!(self = [super init])) return nil;
    _camera = [[ELDevice alloc] init];
    _provider = [CMIOExtensionProvider providerWithSource:self clientQueue:dispatch_get_main_queue()];
    if (!_camera || ![_provider addDevice:_camera.device error:NULL]) return nil;
    return self;
}
- (BOOL)connectClient:(CMIOExtensionClient *)client error:(NSError **)error { return YES; }
- (void)disconnectClient:(CMIOExtensionClient *)client { [_camera disconnect:client]; }
- (NSSet *)availableProperties {
    return [NSSet setWithObjects:CMIOExtensionPropertyProviderName, CMIOExtensionPropertyProviderManufacturer, nil];
}
- (CMIOExtensionProviderProperties *)providerPropertiesForProperties:(NSSet *)keys error:(NSError **)error {
    CMIOExtensionProviderProperties *props = [CMIOExtensionProviderProperties providerPropertiesWithDictionary:@{}];
    if ([keys containsObject:CMIOExtensionPropertyProviderManufacturer]) props.manufacturer = @"Evani";
    if ([keys containsObject:CMIOExtensionPropertyProviderName]) props.name = EL_NAME;
    return props;
}
- (BOOL)setProviderProperties:(CMIOExtensionProviderProperties *)props error:(NSError **)error {
    return props.propertiesDictionary.count == 0 || ELReject(error);
}
@end

#ifndef EL_CAMERA_TEST
int main(void) {
    @autoreleasepool {
        if (!ELOwnTeam(EL_BUNDLE)) return 1;
        static ELProvider *service;
        service = [ELProvider new];
        if (!service) return 2;
        [CMIOExtensionProvider startServiceWithProvider:service.provider];
    }
    dispatch_main();
}
#endif
