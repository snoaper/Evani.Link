// The only producer is a local agent. No audio samples can be read via properties.
#pragma once
#include <stdint.h>
#define EL_MIC_UID "app.evani.link.microphone.v1"
#define EL_MIC_NAME "Evani.Link Microphone"
#define EL_MIC_PACKET 0x656c6d31u /* elm1 */
#define EL_MIC_VERSION 1u
#define EL_MIC_RATE 48000u
#define EL_MIC_SAMPLES 960u
#define EL_MIC_RESET 1u
#define EL_MIC_SILENCE 2u

// One fixed 20 ms frame, in the same little-endian PCM format as the Link stream.
typedef struct {
    uint32_t version;
    uint32_t flags;
    int16_t pcm[EL_MIC_SAMPLES];
} EvaniMicFrame;
