// Optional, explicitly requested hardware check. Resolve only the Evani input.
// Count the agent's synthetic 1 kHz signal. Never log or save audio.
#include <CoreAudio/CoreAudio.h>
#include <math.h>
#include <stdatomic.h>
#include <stdio.h>
#include <unistd.h>
#include "microphone.h"

uint32_t evani_mic_device(void);
int32_t evani_mic_running(uint32_t);
static atomic_uint samples, audible, crossings, top;
static atomic_int prior;

static OSStatus inspect(AudioDeviceID id, const AudioTimeStamp *now, const AudioBufferList *in,
                        const AudioTimeStamp *capture, AudioBufferList *output,
                        const AudioTimeStamp *playback, void *ctx) {
    if (!in || in->mNumberBuffers != 1 || in->mBuffers[0].mNumberChannels != 1 ||
        !in->mBuffers[0].mData) return noErr;
    unsigned n = in->mBuffers[0].mDataByteSize / sizeof(float);
    const float *f = in->mBuffers[0].mData;
    int prev = atomic_load(&prior);
    unsigned nonzero = 0, changes = 0, peak = 0;
    for (unsigned i = 0; i < n; ++i) {
        if (!isfinite(f[i]) || fabsf(f[i]) > 1.0f) continue;
        int s = (int)lrintf(f[i] * 32768.f);
        if (s > 32 && prev <= 0) ++changes;
        if (abs(s) > 32) { ++nonzero; prev = s; }
        if ((unsigned)abs(s) > peak) peak = abs(s);
    }
    atomic_store(&prior, prev);
    atomic_fetch_add(&samples, n);
    atomic_fetch_add(&audible, nonzero);
    atomic_fetch_add(&crossings, changes);
    if (peak > atomic_load(&top)) atomic_store(&top, peak);
    return noErr;
}

int main(void) {
    uint32_t id = evani_mic_device();
    if (!id || evani_mic_running(id) != 0) {
        fputs("Evani.Link Microphone must be installed and idle.\n", stderr);
        return 2;
    }
    AudioDeviceIOProcID token = NULL;
    if (AudioDeviceCreateIOProcID(id, inspect, NULL, &token)) return 3;
    if (AudioDeviceStart(id, token)) {
        AudioDeviceDestroyIOProcID(id, token);
        return 4;
    }
    for (int i = 0; i < 80 && !atomic_load(&audible); ++i) usleep(100000);
    unsigned begin = atomic_load(&samples);
    unsigned signals = atomic_load(&audible), waves = atomic_load(&crossings);
    sleep(4);
    AudioDeviceStop(id, token);
    AudioDeviceDestroyIOProcID(id, token);
    unsigned length = atomic_load(&samples) - begin;
    unsigned n = atomic_load(&audible) - signals, peak = atomic_load(&top);
    waves = atomic_load(&crossings) - waves;
    double hz = length ? waves * 48000. / length : 0.;
    printf("Evani.Link Microphone 48 kHz mono, %u samples, %.1f Hz, peak %u, %u nonzero\n",
           length, hz, peak, n);
    return length > 175000 && n > length * 0.9 && hz > 985 && hz < 1015 &&
           peak >= 8180 && peak <= 8200 ? 0 : 5;
}
