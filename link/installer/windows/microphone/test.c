// Portable test for the exact FIFO compiled into the capture circuit.
#include "queue.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
int main(void) {
    EvaniQueue q = {0};
    EvaniMicFrame frame = {EL_MIC_VERSION, 0, {0}};
    int16_t out[EL_MIC_SAMPLES];
    frame.pcm[0] = 123;
    assert(el_write(&q, &frame, 17, 1));
    assert(!el_write(&q, &frame, 19, 2));
    el_read(&q, out, EL_MIC_SAMPLES, 3);
    assert(out[0] == 0);
    frame.pcm[0] = 456;
    assert(el_write(&q, &frame, 17, 4));
    el_read(&q, out, EL_MIC_SAMPLES, 5);
    assert(out[0] == 123 && !out[959]);
    el_read(&q, out, EL_MIC_SAMPLES, 6);
    assert(out[0] == 456);
    frame.flags = EL_MIC_SILENCE;
    assert(el_write(&q, &frame, 17, 7));
    assert(!q.used && !q.writer);
    frame.flags = 0;
    for (uint32_t i = 0; i < 360000; ++i) {
        frame.pcm[0] = (int16_t)(i | 1);
        assert(el_write(&q, &frame, 17, 10 + i));
        if (i % 7) el_read(&q, out, 477, 10 + i);
        assert(q.used <= EL_FIFO_SAMPLES && q.head < EL_FIFO_SAMPLES);
    }
    el_read(&q, out, EL_MIC_SAMPLES, q.deadline);
    for (size_t i = 0; i < EL_MIC_SAMPLES; ++i) assert(!out[i]);
    frame.flags = EL_MIC_RESET;
    assert(el_write(&q, &frame, 19, EL_EXPIRE_100NS + 800000));
    assert(q.used == EL_MIC_SAMPLES);
    frame.flags = 4;
    assert(!el_write(&q, &frame, 19, EL_EXPIRE_100NS + 810000));
    puts("Windows queue passed. Two hours of synthetic frames, overflow, mute and producer loss.");
}
