// Evani.Link Microphone, a fixed-format, input-only Core Audio device.
// The HAL delivers framed PCM over a custom CFData property. The plug-in
// has no file, network, device capture or speaker code.
#include <CoreAudio/AudioServerPlugIn.h>
#include <mach/mach_time.h>
#include <math.h>
#include <pthread.h>
#include <string.h>
#include "timeline.h"

typedef AudioServerPlugInDriverRef Driver;
typedef const AudioObjectPropertyAddress *Address;
enum { Plugin = kAudioObjectPlugInObject, Mic = 2, Stream = 3, Period = 512 };
static AudioServerPlugInDriverInterface table;
static AudioServerPlugInDriverInterface *vtable = &table;
static AudioServerPlugInHostRef host;
static _Atomic UInt32 refs = 1, clients = 0, active = 1;
static EvaniTimeline timeline;
static UInt64 epoch, lease;
static double ticksPerSample;
static pthread_mutex_t writing = PTHREAD_MUTEX_INITIALIZER;
static pid_t producer;
static bool valid(Driver d) { return d == &vtable; }
static bool device(Driver d, AudioObjectID id) { return valid(d) && id == Mic; }

__attribute__((visibility("default")))
void *EvaniMicFactory(CFAllocatorRef allocator, CFUUIDRef requested) {
    if (!requested || !CFEqual(requested, kAudioServerPlugInTypeUUID)) return NULL;
    return &vtable;
}

static ULONG retain(void *d) {
    return valid(d) ? atomic_fetch_add(&refs, 1) + 1 : 0;
}
static ULONG release(void *d) {
    if (!valid(d)) return 0;
    UInt32 n = atomic_load(&refs);
    while (n && !atomic_compare_exchange_weak(&refs, &n, n - 1)) {}
    // Singleton owned by the bundle, with no resources to free at zero.
    return n ? n - 1 : 0;
}
static HRESULT query(void *d, REFIID requested, LPVOID *out) {
    if (!out || !valid(d)) return E_POINTER;
    *out = NULL;
    CFUUIDRef uuid = CFUUIDCreateFromUUIDBytes(NULL, requested);
    if (!uuid) return E_NOINTERFACE;
    bool ok = CFEqual(uuid, IUnknownUUID) || CFEqual(uuid, kAudioServerPlugInDriverInterfaceUUID);
    CFRelease(uuid);
    if (!ok) return E_NOINTERFACE;
    retain(d);
    *out = d;
    return S_OK;
}

static OSStatus initialize(Driver d, AudioServerPlugInHostRef h) {
    if (!valid(d)) return kAudioHardwareBadObjectError;
    mach_timebase_info_data_t info;
    if (mach_timebase_info(&info) != KERN_SUCCESS || !info.numer || !info.denom)
        return kAudioHardwareUnspecifiedError;
    host = h;
    ticksPerSample = (1e9 * info.denom / info.numer) / EL_MIC_RATE;
    lease = (UInt64)(ticksPerSample * EL_MIC_RATE * 0.18);
    epoch = mach_absolute_time();
    return noErr;
}

static OSStatus create(Driver d, CFDictionaryRef desc, const AudioServerPlugInClientInfo *client,
                       AudioObjectID *out) { return kAudioHardwareUnsupportedOperationError; }
static OSStatus destroy(Driver d, AudioObjectID id) { return kAudioHardwareUnsupportedOperationError; }
static OSStatus client(Driver d, AudioObjectID id, const AudioServerPlugInClientInfo *info) {
    return device(d, id) ? noErr : kAudioHardwareBadObjectError;
}
static OSStatus configure(Driver d, AudioObjectID id, UInt64 action, void *details) {
    return device(d, id) ? noErr : kAudioHardwareBadObjectError;
}

static const AudioStreamBasicDescription mono = {
    .mSampleRate = EL_MIC_RATE, .mFormatID = kAudioFormatLinearPCM,
    .mFormatFlags = kAudioFormatFlagsNativeFloatPacked,
    .mBytesPerPacket = 4, .mFramesPerPacket = 1, .mBytesPerFrame = 4,
    .mChannelsPerFrame = 1, .mBitsPerChannel = 32
};
static const AudioValueRange rate = { EL_MIC_RATE, EL_MIC_RATE };

typedef union {
    UInt32 u;
    Float64 f;
    CFTypeRef cf;
    AudioValueRange range;
    AudioStreamBasicDescription format;
    AudioStreamRangedDescription supported;
    AudioServerPlugInCustomPropertyInfo custom;
    AudioChannelLayout layout;
} Data;

typedef struct {
    Data data;
    UInt32 bytes;
    bool isCF, writable;
} Value;

#define PUT(field, x) do { v->data.field = (x); v->bytes = sizeof(v->data.field); return true; } while (0)
#define STRING(x) do { v->isCF = true; PUT(cf, CFSTR(x)); } while (0)

// All size, presence, read and write checks share this description.
static bool describe(AudioObjectID id, Address a, Value *v) {
    if (!a || id < Plugin || id > Stream || a->mElement != kAudioObjectPropertyElementMain)
        return false;
    bool input = a->mScope == kAudioObjectPropertyScopeInput;
    bool output = a->mScope == kAudioObjectPropertyScopeOutput;
    if (a->mScope != kAudioObjectPropertyScopeGlobal && !input && !output) return false;
    UInt32 key = a->mSelector;
    switch (key) {
        case kAudioObjectPropertyBaseClass: PUT(u, kAudioObjectClassID);
        case kAudioObjectPropertyClass:
            PUT(u, id == Plugin ? kAudioPlugInClassID : id == Mic ? kAudioDeviceClassID : kAudioStreamClassID);
        case kAudioObjectPropertyOwner: PUT(u, id == Plugin ? kAudioObjectUnknown : id - 1);
        case kAudioObjectPropertyName:
        case kAudioObjectPropertyModelName: STRING(EL_MIC_NAME);
        case kAudioObjectPropertyManufacturer: STRING("Evani");
        case kAudioObjectPropertyOwnedObjects:
            if (id == Stream || (id == Mic && output)) return true;
            PUT(u, id + 1);
        case kAudioObjectPropertyControlList: return true;
        case kAudioObjectPropertyCustomPropertyInfoList:
            if (id != Mic) return true;
            PUT(custom, ((AudioServerPlugInCustomPropertyInfo){
                EL_MIC_PACKET, kAudioServerPlugInCustomPropertyDataTypeCFPropertyList,
                kAudioServerPlugInCustomPropertyDataTypeNone }));
    }
    if (id == Plugin) {
        switch (key) {
            case kAudioPlugInPropertyBundleID: STRING("app.evani.link.microphone");
            case kAudioPlugInPropertyDeviceList:
            case kAudioPlugInPropertyTranslateUIDToDevice: PUT(u, Mic);
            case kAudioPlugInPropertyResourceBundle: STRING("");
            case kAudioPlugInPropertyBoxList:
            case kAudioPlugInPropertyClockDeviceList: return true;
            case kAudioPlugInPropertyTranslateUIDToBox:
            case kAudioPlugInPropertyTranslateUIDToClockDevice: PUT(u, kAudioObjectUnknown);
            default: return false;
        }
    }
    if (id == Mic) {
        switch (key) {
            case kAudioDevicePropertyDeviceUID: STRING(EL_MIC_UID);
            case kAudioDevicePropertyModelUID: STRING("app.evani.link.microphone.model");
            case kAudioDevicePropertyTransportType: PUT(u, kAudioDeviceTransportTypeVirtual);
            case kAudioDevicePropertyRelatedDevices: PUT(u, Mic);
            case kAudioDevicePropertyClockDomain:
            case kAudioDevicePropertyLatency:
            case kAudioDevicePropertySafetyOffset:
            case kAudioDevicePropertyIsHidden:
            case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: PUT(u, 0);
            case kAudioDevicePropertyDeviceCanBeDefaultDevice: PUT(u, input ? 1 : 0);
            case kAudioDevicePropertyDeviceIsAlive: PUT(u, 1);
            case kAudioDevicePropertyDeviceIsRunning: PUT(u, atomic_load(&clients) > 0);
            case kAudioDevicePropertyNominalSampleRate: PUT(f, (Float64)EL_MIC_RATE);
            case kAudioDevicePropertyAvailableNominalSampleRates: PUT(range, rate);
            case kAudioDevicePropertyStreams:
                if (output) return true;
                PUT(u, Stream);
            case kAudioDevicePropertyPreferredChannelLayout:
                if (!input) return false;
                v->data.layout.mChannelLayoutTag = kAudioChannelLayoutTag_Mono;
                v->bytes = offsetof(AudioChannelLayout, mChannelDescriptions);
                return true;
            case kAudioDevicePropertyZeroTimeStampPeriod: PUT(u, Period);
            case kAudioDevicePropertyClockAlgorithm: PUT(u, kAudioDeviceClockAlgorithmRaw);
            case EL_MIC_PACKET:
                if (input || output) return false;
                // Reading returns a version string, never the last samples.
                v->writable = true;
                STRING("evani-mic-1");
            default: return false;
        }
    }
    switch (key) {
        case kAudioStreamPropertyIsActive: v->writable = true; PUT(u, atomic_load(&active));
        case kAudioStreamPropertyDirection:
        case kAudioStreamPropertyStartingChannel: PUT(u, 1);
        case kAudioStreamPropertyLatency: PUT(u, 0);
        case kAudioStreamPropertyTerminalType: PUT(u, kAudioStreamTerminalTypeMicrophone);
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat: PUT(format, mono);
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats:
            PUT(supported, ((AudioStreamRangedDescription){mono, rate}));
        default: return false;
    }
}

static Boolean has(Driver d, AudioObjectID id, pid_t pid, Address a) {
    return valid(d) && describe(id, a, &(Value){0});
}
static OSStatus writable(Driver d, AudioObjectID id, pid_t pid, Address a, Boolean *out) {
    if (!valid(d) || !out) return kAudioHardwareBadObjectError;
    Value v = {0};
    if (!describe(id, a, &v)) return kAudioHardwareUnknownPropertyError;
    *out = v.writable;
    return noErr;
}
static OSStatus sizeOf(Driver d, AudioObjectID id, pid_t pid, Address a, UInt32 qs,
                       const void *q, UInt32 *out) {
    if (!valid(d) || !out) return kAudioHardwareBadObjectError;
    Value v = {0};
    if (!describe(id, a, &v)) return kAudioHardwareUnknownPropertyError;
    *out = v.bytes;
    return noErr;
}
static OSStatus get(Driver d, AudioObjectID id, pid_t pid, Address a, UInt32 qs, const void *q,
                    UInt32 bytes, UInt32 *size, void *out) {
    if (!valid(d) || !size) return kAudioHardwareBadObjectError;
    *size = 0;
    Value v = {0};
    if (!describe(id, a, &v)) return kAudioHardwareUnknownPropertyError;
    if (!v.bytes) return noErr;
    if (!out || bytes < v.bytes) return kAudioHardwareBadPropertySizeError;
    if (a->mSelector == kAudioPlugInPropertyTranslateUIDToDevice) {
        CFStringRef uid;
        if (!q || qs != sizeof uid) return kAudioHardwareBadPropertySizeError;
        memcpy(&uid, q, sizeof uid);
        if (!uid || !CFEqual(uid, CFSTR(EL_MIC_UID))) v.data.u = kAudioObjectUnknown;
    }
    if (v.isCF) CFRetain(v.data.cf);
    memcpy(out, &v.data, v.bytes);
    *size = v.bytes;
    return noErr;
}

static uint64_t position(void) {
    return (uint64_t)((mach_absolute_time() - epoch) / ticksPerSample);
}

static OSStatus inject(pid_t pid, CFTypeRef value) {
    EvaniMicFrame packet;
    if (!value || CFGetTypeID(value) != CFDataGetTypeID() || CFDataGetLength(value) != sizeof packet)
        return kAudioHardwareBadPropertySizeError;
    CFDataGetBytes(value, CFRangeMake(0, sizeof packet), (UInt8 *)&packet);
    if (packet.version != EL_MIC_VERSION || packet.flags & ~(EL_MIC_RESET | EL_MIC_SILENCE))
        return kAudioHardwareIllegalOperationError;
    pthread_mutex_lock(&writing);
    const uint64_t now = mach_continuous_time();
    OSStatus result = noErr;
    if (producer != pid && now < atomic_load(&timeline.expires)) {
        result = kAudioHardwareIllegalOperationError;
    } else {
        producer = pid;
        if (!atomic_load(&clients) || !atomic_load(&active)) {
            cut_audio(&timeline);
        } else {
            schedule_frame(&timeline, &packet, position(), now, lease);
        }
    }
    pthread_mutex_unlock(&writing);
    return result;
}

static OSStatus set(Driver d, AudioObjectID id, pid_t pid, Address a, UInt32 qs, const void *q,
                    UInt32 bytes, const void *data) {
    Value v = {0};
    if (!valid(d)) return kAudioHardwareBadObjectError;
    if (!describe(id, a, &v)) return kAudioHardwareUnknownPropertyError;
    if (!v.writable) return kAudioHardwareIllegalOperationError;
    if (!data || bytes != v.bytes) return kAudioHardwareBadPropertySizeError;
    if (a->mSelector == EL_MIC_PACKET) {
        CFTypeRef value;
        memcpy(&value, data, sizeof value);
        return inject(pid, value);
    }
    UInt32 enabled;
    memcpy(&enabled, data, sizeof enabled);
    if (enabled > 1) return kAudioHardwareIllegalOperationError;
    if (atomic_exchange(&active, enabled) != enabled) {
        pthread_mutex_lock(&writing);
        cut_audio(&timeline);
        pthread_mutex_unlock(&writing);
        if (host) host->PropertiesChanged(host, Stream, 1, a);
    }
    return noErr;
}

static OSStatus start(Driver d, AudioObjectID id, UInt32 clientID) {
    if (!device(d, id)) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&writing);
    if (atomic_fetch_add(&clients, 1) == 0) cut_audio(&timeline);
    pthread_mutex_unlock(&writing);
    return noErr;
}
static OSStatus stop(Driver d, AudioObjectID id, UInt32 clientID) {
    if (!device(d, id)) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&writing);
    bool running = atomic_load(&clients) > 0;
    if (running && atomic_fetch_sub(&clients, 1) == 1) cut_audio(&timeline);
    pthread_mutex_unlock(&writing);
    return running ? noErr : kAudioHardwareIllegalOperationError;
}
static OSStatus timestamp(Driver d, AudioObjectID id, UInt32 clientID,
                          Float64 *sample, UInt64 *time, UInt64 *seed) {
    if (!device(d, id) || !sample || !time || !seed) return kAudioHardwareBadObjectError;
    UInt64 frame = (position() / Period) * Period;
    *sample = (double)frame;
    *time = epoch + (UInt64)(frame * ticksPerSample);
    *seed = 1;
    return noErr;
}
static OSStatus will(Driver d, AudioObjectID id, UInt32 clientID, UInt32 op,
                     Boolean *yes, Boolean *inPlace) {
    if (!device(d, id) || !yes || !inPlace) return kAudioHardwareBadObjectError;
    *yes = op == kAudioServerPlugInIOOperationReadInput;
    *inPlace = true;
    return noErr;
}
static OSStatus boundary(Driver d, AudioObjectID id, UInt32 clientID, UInt32 op,
                         UInt32 n, const AudioServerPlugInIOCycleInfo *cycle) {
    return device(d, id) ? noErr : kAudioHardwareBadObjectError;
}
static OSStatus perform(Driver d, AudioObjectID id, AudioObjectID stream, UInt32 clientID,
                        UInt32 op, UInt32 n, const AudioServerPlugInIOCycleInfo *cycle,
                        void *main, void *secondary) {
    if (!device(d, id) || stream != Stream || !cycle || !main) return kAudioHardwareBadObjectError;
    if (op != kAudioServerPlugInIOOperationReadInput) return kAudioHardwareUnsupportedOperationError;
    double at = cycle->mInputTime.mSampleTime;
    if (!atomic_load(&active) || !atomic_load(&clients) || !isfinite(at) || at < 0 || at >= EL_LIMIT) {
        memset(main, 0, (size_t)n * sizeof(float));
    } else {
        render_audio(&timeline, main, n, (uint64_t)at, mach_continuous_time());
    }
    return noErr;
}

static AudioServerPlugInDriverInterface table = {
    .QueryInterface = query, .AddRef = retain, .Release = release,
    .Initialize = initialize, .CreateDevice = create, .DestroyDevice = destroy,
    .AddDeviceClient = client, .RemoveDeviceClient = client,
    .PerformDeviceConfigurationChange = configure, .AbortDeviceConfigurationChange = configure,
    .HasProperty = has, .IsPropertySettable = writable, .GetPropertyDataSize = sizeOf,
    .GetPropertyData = get, .SetPropertyData = set,
    .StartIO = start, .StopIO = stop, .GetZeroTimeStamp = timestamp,
    .WillDoIOOperation = will, .BeginIOOperation = boundary, .DoIOOperation = perform, .EndIOOperation = boundary
};
