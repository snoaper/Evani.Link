// Exercise the actual audio callback buffer without opening a capture device
// or asking for screen, audio or microphone permission.
#import "../crates/link-audio/native/screen-mac.m"
#include <assert.h>

int main(void) {
    @autoreleasepool {
        EVComputerSound *sink = [EVComputerSound new];
        atomic_init(&sink->failed, false);
        void *ctx = (__bridge void *)sink;
        float result[2 * kBlock];
        float stereo[2 * kBlock];
        float left[kBlock], right[kBlock];
        for (size_t i = 0; i < kBlock; ++i) {
            left[i] = stereo[2*i] = (float)i / kBlock;
            right[i] = stereo[2*i + 1] = -left[i];
        }
        AudioBufferList pair = {1, {{2, sizeof(stereo), stereo}}};
        // A short or malformed frame must never read off the end.
        [sink append:&pair frames:kBlock + 1];
        assert(!sink->pending);
        assert(evani_sound_read(ctx, result) == 0);
        [sink append:&pair frames:kBlock];
        assert(evani_sound_read(ctx, result) == 1);
        assert(!memcmp(stereo, result, sizeof(result)));

        struct { AudioBufferList list; AudioBuffer second; } planar = {
            {2, {{1, sizeof(left), left}}}, {1, sizeof(right), right}
        };
        [sink append:&planar.list frames:kBlock/2];
        assert(evani_sound_read(ctx, result) == 0);
        planar.list.mBuffers[0].mData = left + kBlock/2;
        planar.second.mData = right + kBlock/2;
        [sink append:&planar.list frames:kBlock/2];
        assert(evani_sound_read(ctx, result) == 1);
        assert(!memcmp(stereo, result, sizeof(result)));

        // On overload retain the newest audio, signalling one gap.
        for (int i = 0; i < kRing/kBlock + 1; ++i) {
            stereo[0] = (float)i;
            [sink append:&pair frames:kBlock];
        }
        assert(sink->pending == kRing);
        for (int i = 0; i < kRing/kBlock; ++i) {
            assert(evani_sound_read(ctx, result) == (i == 0 ? 2 : 1));
            assert(result[0] == (float)(i + 1));
        }
        assert(evani_sound_read(ctx, result) == 0);
        atomic_store(&sink->failed, true);
        assert(evani_sound_read(ctx, result) == -1);
        puts("Computer sound buffer passed interleaved, planar, short, overflow and stop checks.");
    }
    return 0;
}
