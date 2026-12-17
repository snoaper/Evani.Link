// Client side, linked only into the agent. Resolve by permanent UID, not
// localized display name or default input. No audio capture or playback here.
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <string.h>
#include "microphone.h"

static const AudioObjectPropertyAddress packet = {
    EL_MIC_PACKET, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain
};

uint32_t evani_mic_device(void) {
    AudioObjectPropertyAddress lookup = {
        kAudioHardwarePropertyTranslateUIDToDevice,
        kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain
    };
    CFStringRef uid = CFSTR(EL_MIC_UID);
    AudioObjectID id = kAudioObjectUnknown;
    UInt32 size = sizeof id;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &lookup, sizeof uid, &uid, &size, &id) ||
        size != sizeof id || id == kAudioObjectUnknown) return 0;
    CFTypeRef version = NULL;
    size = sizeof version;
    if (AudioObjectGetPropertyData(id, &packet, 0, NULL, &size, &version) || !version) return 0;
    Boolean compatible = CFEqual(version, CFSTR("evani-mic-1"));
    CFRelease(version);
    return compatible ? id : 0;
}

int32_t evani_mic_running(uint32_t id) {
    AudioObjectPropertyAddress running = {
        kAudioDevicePropertyDeviceIsRunningSomewhere,
        kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain
    };
    UInt32 busy = 0, size = sizeof busy;
    if (AudioObjectGetPropertyData(id, &running, 0, NULL, &size, &busy) || size != sizeof busy)
        return -1;
    return busy != 0;
}

int32_t evani_mic_push(uint32_t id, const uint8_t *pcm, uint32_t flags) {
    EvaniMicFrame frame = {.version = EL_MIC_VERSION, .flags = flags};
    if (pcm) memcpy(frame.pcm, pcm, sizeof frame.pcm);
    CFDataRef blob = CFDataCreate(NULL, (const UInt8 *)&frame, sizeof frame);
    if (!blob) return kAudioHardwareUnspecifiedError;
    OSStatus status = AudioObjectSetPropertyData(id, &packet, 0, NULL, sizeof blob, &blob);
    CFRelease(blob);
    return status;
}
