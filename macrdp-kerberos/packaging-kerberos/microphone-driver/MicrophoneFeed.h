// The sound on its way from the server to the apps that record. No DriverKit in here, so that
// test/feed_test.cpp can run on the Mac itself.
#ifndef MicrophoneFeed_h
#define MicrophoneFeed_h
#include <stdint.h>
#include <string.h>

/// Stereo 16-bit frames in, Float32 frames out, at the same rate. The caller serialises the calls.
///
/// Apps read by the device's clock and the client sends by its own, over a network. `offset` ties the two:
/// the read that ends at device time `t` ends at frame `t + offset` of what arrived. It is chosen so that
/// `kDelay` frames are in reserve, and chosen again when the reserve runs out or grows past `kMaxDelay`.
class MicrophoneFeed
{
public:
    static constexpr uint32_t kRate = 44100;
    static constexpr uint32_t kChannels = 2;
    static constexpr uint64_t kFrames = 32768;
    static constexpr uint64_t kDelay = kRate * 40 / 1000;
    static constexpr uint64_t kMaxDelay = kRate * 120 / 1000;

    void write(const int16_t * samples, uint32_t frames)
    {
        for (uint32_t i = 0; i < frames; i++, written++) {
            int16_t * slot = &ring[written % kFrames * kChannels];
            slot[0] = samples[i * kChannels];
            slot[1] = samples[i * kChannels + 1];
        }
    }

    /// The frames of the device's time `time` onwards, into `out`, a ring of `outFrames` frames. Several apps
    /// may read the same time, and get the same sound.
    void read(uint64_t time, uint32_t frames, float * out, uint64_t outFrames)
    {
        uint64_t end = time + frames;
        if (playing) {
            int64_t reserve = (int64_t)(written - (end + offset));
            if (reserve < 0) {
                playing = false;
                resume = written + kDelay;
            } else if (reserve > (int64_t)kMaxDelay) {
                offset = written - kDelay - end;
            }
        } else if (written >= resume) {
            playing = true;
            offset = written - kDelay - end;
            // Nothing from before the pause is heard twice.
            first = resume - kDelay;
        }
        for (uint32_t i = 0; i < frames; i++) {
            uint64_t from = time + i + offset;
            float * slot = &out[(time + i) % outFrames * kChannels];
            // The first test also covers a frame from before the start, which wraps to a huge number.
            bool there = playing && from < written && from >= first && written - from <= kFrames;
            const int16_t * sample = &ring[from % kFrames * kChannels];
            slot[0] = there ? sample[0] / 32768.0f : 0;
            slot[1] = there ? sample[1] / 32768.0f : 0;
        }
    }

    /// Forget the sound, when the session ends.
    void clear()
    {
        memset(ring, 0, sizeof(ring));
        playing = false;
        resume = written + kDelay;
    }

private:
    int16_t ring[kFrames * kChannels] = {};
    uint64_t written = 0;
    uint64_t offset = 0;
    uint64_t resume = kDelay;
    uint64_t first = 0;
    bool playing = false;
};

#endif
