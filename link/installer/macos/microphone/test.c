// Exercise the real compiled CFPlugIn with a small in-process host. No
// hardware, Core Audio service, microphone permission or installation required.
#include <CoreAudio/AudioServerPlugIn.h>
#include <assert.h>
#include <dlfcn.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
#include "timeline.h"

static AudioServerPlugInDriverRef ref;
static AudioObjectID mic, stream;
static AudioObjectPropertyAddress address(UInt32 selector) {
    return (AudioObjectPropertyAddress){selector, kAudioObjectPropertyScopeGlobal, 0};
}
static void read_value(UInt32 id, UInt32 selector, size_t size, void *out) {
    UInt32 n = 0;
    AudioObjectPropertyAddress a = address(selector);
    assert((*ref)->HasProperty(ref, id, 42, &a));
    assert(!(*ref)->GetPropertyDataSize(ref, id, 42, &a, 0, NULL, &n) && n == size);
    assert((*ref)->GetPropertyData(ref, id, 42, &a, 0, NULL, n-1, &n, out) == kAudioHardwareBadPropertySizeError);
    assert(!(*ref)->GetPropertyData(ref, id, 42, &a, 0, NULL, (UInt32)size, &n, out) && n == size);
}
static OSStatus inject(pid_t pid, const EvaniMicFrame *frame, size_t len) {
    CFDataRef blob = CFDataCreate(NULL, (const UInt8 *)frame, len);
    AudioObjectPropertyAddress a = address(EL_MIC_PACKET);
    OSStatus status = (*ref)->SetPropertyData(ref, mic, pid, &a, 0, NULL, sizeof blob, &blob);
    CFRelease(blob);
    return status;
}
static void pull(Float64 when, UInt32 n, float *out) {
    AudioServerPlugInIOCycleInfo cycle = {.mInputTime = {.mSampleTime = when}};
    assert(!(*ref)->DoIOOperation(ref, mic, stream, 1, kAudioServerPlugInIOOperationReadInput,
                                  n, &cycle, out, NULL));
}
static void silence(float *out, size_t n) {
    for (size_t i = 0; i < n; ++i) assert(out[i] == 0);
}

static void stress(void) {
    static EvaniTimeline t;
    EvaniMicFrame frame = {.version = 1};
    float out[EL_MIC_SAMPLES];
    // Two hours worth of wrapped slots, deterministic artificial clock.
    for (uint64_t i = 0; i < 360000; ++i) {
        frame.pcm[0] = (int16_t)(i | 1);
        frame.pcm[959] = (int16_t)(-frame.pcm[0]);
        uint64_t time = i * EL_MIC_SAMPLES;
        schedule_frame(&t, &frame, time, i, 9);
        render_audio(&t, out, EL_MIC_SAMPLES, time + EL_DELAY, i);
        assert(out[0] == frame.pcm[0] / 32768.f && out[959] == frame.pcm[959] / 32768.f);
        if (i % 800 == 0) {
            render_audio(&t, out, EL_MIC_SAMPLES, time + EL_DELAY, i + 10);
            silence(out, EL_MIC_SAMPLES);
            cut_audio(&t);
            render_audio(&t, out, EL_MIC_SAMPLES, time + EL_DELAY, i);
            silence(out, EL_MIC_SAMPLES);
        }
    }
}

int main(int argc, char **argv) {
    assert(argc == 2);
    void *lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!lib) { fprintf(stderr, "%s\n", dlerror()); return 1; }
    void *(*factory)(CFAllocatorRef, CFUUIDRef) = dlsym(lib, "EvaniMicFactory");
    assert(factory && !factory(NULL, IUnknownUUID));
    ref = factory(NULL, kAudioServerPlugInTypeUUID);
    assert(ref);
    void *iface = NULL;
    assert(!(*ref)->QueryInterface(ref, CFUUIDGetUUIDBytes(kAudioServerPlugInDriverInterfaceUUID), &iface));
    assert(iface == ref);
    AudioServerPlugInHostInterface host = {0};
    assert(!(*ref)->Initialize(ref, &host));
    read_value(1, kAudioPlugInPropertyDeviceList, sizeof mic, &mic);
    read_value(mic, kAudioDevicePropertyStreams, sizeof stream, &stream);
    AudioObjectPropertyAddress output = {kAudioDevicePropertyStreams, kAudioObjectPropertyScopeOutput, 0};
    UInt32 size = 999;
    assert(!(*ref)->GetPropertyDataSize(ref, mic, 1, &output, 0, NULL, &size) && size == 0);
    AudioStreamBasicDescription fmt;
    read_value(stream, kAudioStreamPropertyPhysicalFormat, sizeof fmt, &fmt);
    assert(fmt.mChannelsPerFrame == 1 && fmt.mSampleRate == EL_MIC_RATE && fmt.mBytesPerFrame == 4);
    Boolean read = 0, inplace = 0;
    assert(!(*ref)->WillDoIOOperation(ref, mic, 1, kAudioServerPlugInIOOperationReadInput, &read, &inplace));
    assert(read && inplace);
    assert(!(*ref)->StartIO(ref, mic, 1));
    assert(!(*ref)->StartIO(ref, mic, 2));
    EvaniMicFrame f = {.version = 1};
    for (size_t i = 0; i < EL_MIC_SAMPLES; ++i) f.pcm[i] = (i % 2) ? 16384 : -32768;
    Float64 at;
    UInt64 time, seed;
    assert(!(*ref)->GetZeroTimeStamp(ref, mic, 1, &at, &time, &seed));
    float buf[8192], second[8192];
    pull(at, 8192, buf);
    silence(buf, 8192);
    assert(inject(42, &f, 4) == kAudioHardwareBadPropertySizeError);
    f.version = 2;
    assert(inject(42, &f, sizeof f) != 0);
    f.version = 1;
    assert(!inject(42, &f, sizeof f));
    assert(inject(43, &f, sizeof f) != 0);
    assert(!(*ref)->StopIO(ref, mic, 1));
    pull(at, 8192, buf);
    size_t count = 0;
    for (size_t i = 0; i < 8192; ++i) {
        if (buf[i]) assert(buf[i] == ((count++ % 2) ? 0.5f : -1.f));
    }
    assert(count == EL_MIC_SAMPLES);
    pull(at, 8192, second);
    assert(!memcmp(buf, second, sizeof buf));
    CFTypeRef version;
    read_value(mic, EL_MIC_PACKET, sizeof version, &version);
    assert(CFEqual(version, CFSTR("evani-mic-1")));
    CFRelease(version);
    f.flags = EL_MIC_SILENCE;
    assert(!inject(42, &f, sizeof f));
    pull(at, 8192, buf);
    silence(buf, 8192);
    assert(!(*ref)->StopIO(ref, mic, 2));
    assert((*ref)->StopIO(ref, mic, 2) != 0);
    (*ref)->Release(ref);
    dlclose(lib);
    stress();
    puts("Evani.Link Microphone passed HAL, silence, fan-out and two simulated hours of 48 kHz PCM.");
}
