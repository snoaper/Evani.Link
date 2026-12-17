// One producer under the property lock. Any number of real-time readers.
// A slot is valid only for the precise sample time in its upper 48 bits.
// The same cycle can therefore be read by several clients without consuming it.
#pragma once
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "microphone.h"

#define EL_DEPTH 16384u
#define EL_DELAY (2u * EL_MIC_SAMPLES)
#define EL_LIMIT ((UINT64_C(1) << 48) - EL_DEPTH)
_Static_assert(ATOMIC_LLONG_LOCK_FREE == 2, "audio timestamps must be lock-free");
typedef struct {
    _Atomic uint64_t slot[EL_DEPTH];
    _Atomic uint64_t first;
    _Atomic uint64_t expires;
    uint64_t next;
} EvaniTimeline;

static void cut_audio(EvaniTimeline *t) {
    atomic_store_explicit(&t->expires, 0, memory_order_release);
    // A fresh start may reuse some scheduled times. Invalidate those slots,
    // including samples already delivered before sleep. This is never run by IO.
    if (t->next != 0) {
        for (size_t i = 0; i < EL_DEPTH; ++i)
            atomic_store_explicit(&t->slot[i], UINT64_MAX, memory_order_relaxed);
        t->next = 0;
    }
}

// Account for network jitter while keeping a firm limit on delay. Any missing
// audio stays silent. Flags and a bounded lease handle mute, crashes and sleep.
static void schedule_frame(EvaniTimeline *t, const EvaniMicFrame *frame,
                           uint64_t now, uint64_t tick, uint64_t lease) {
    if (frame->flags & EL_MIC_SILENCE || now >= EL_LIMIT) {
        cut_audio(t);
        return;
    }
    if ((frame->flags & EL_MIC_RESET) || t->next < now ||
        t->next > now + 3u * EL_DELAY || tick >= atomic_load(&t->expires)) {
        cut_audio(t);
        t->next = now + EL_DELAY;
        atomic_store(&t->first, t->next);
    }
    for (size_t i = 0; i < EL_MIC_SAMPLES; ++i) {
        uint64_t at = t->next++;
        uint64_t sample = (at << 16) | (uint16_t)frame->pcm[i];
        atomic_store_explicit(&t->slot[at % EL_DEPTH], sample, memory_order_relaxed);
    }
    atomic_store_explicit(&t->expires, tick + lease, memory_order_release);
}

static void render_audio(const EvaniTimeline *t, float *out, uint32_t frames,
                         uint64_t start, uint64_t tick) {
    uint64_t until = atomic_load_explicit(&t->expires, memory_order_acquire);
    uint64_t first = atomic_load(&t->first);
    for (uint32_t i = 0; i < frames; ++i) {
        uint64_t at = start + i;
        uint64_t sample = atomic_load_explicit(&t->slot[at % EL_DEPTH], memory_order_relaxed);
        out[i] = tick < until && at >= first && at < EL_LIMIT && (sample >> 16) == at
            ? (float)(int16_t)(sample & 0xffffu) / 32768.0f : 0.0f;
    }
}
