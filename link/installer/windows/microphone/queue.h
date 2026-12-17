// Bounded mono PCM FIFO used under the device's spin lock. No allocations,
// file IO or arithmetic on unchecked packet lengths in the audio path.
#pragma once
#include "microphone.h"

#define EL_FIFO_SAMPLES (6u * EL_MIC_SAMPLES)
#define EL_EXPIRE_100NS 1800000ull
typedef struct {
    int16_t samples[EL_FIFO_SAMPLES];
    uint32_t head;
    uint32_t used;
    uint32_t writer;
    uint32_t primed;
    uint64_t deadline;
} EvaniQueue;

static void el_clear(EvaniQueue *q) {
    q->head = 0;
    q->used = 0;
    q->writer = 0;
    q->primed = 0;
    q->deadline = 0;
}

static int el_write(EvaniQueue *q, const EvaniMicFrame *frame, uint32_t pid, uint64_t now) {
    if (!pid || frame->version != EL_MIC_VERSION ||
        (frame->flags & ~(EL_MIC_RESET | EL_MIC_SILENCE))) return 0;
    if (now >= q->deadline) el_clear(q);
    if (q->writer && q->writer != pid) return 0;
    if (frame->flags & (EL_MIC_RESET | EL_MIC_SILENCE)) el_clear(q);
    if (frame->flags & EL_MIC_SILENCE) return 1;
    q->writer = pid;
    q->deadline = now + EL_EXPIRE_100NS;
    if (q->used > EL_FIFO_SAMPLES - EL_MIC_SAMPLES) {
        q->head = (q->head + EL_MIC_SAMPLES) % EL_FIFO_SAMPLES;
        q->used -= EL_MIC_SAMPLES;
    }
    uint32_t index = (q->head + q->used) % EL_FIFO_SAMPLES;
    for (uint32_t i = 0; i < EL_MIC_SAMPLES; ++i) {
        q->samples[index++] = frame->pcm[i];
        if (index == EL_FIFO_SAMPLES) index = 0;
    }
    q->used += EL_MIC_SAMPLES;
    if (q->used >= 2u * EL_MIC_SAMPLES) q->primed = 1;
    return 1;
}

static void el_read(EvaniQueue *q, int16_t *out, uint32_t samples, uint64_t now) {
    if (now >= q->deadline) el_clear(q);
    for (uint32_t i = 0; i < samples; ++i) {
        if (q->primed && q->used) {
            out[i] = q->samples[q->head++];
            if (q->head == EL_FIFO_SAMPLES) q->head = 0;
            --q->used;
        } else {
            q->primed = 0;
            out[i] = 0;
        }
    }
}
