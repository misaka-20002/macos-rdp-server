// The sound on its way from the Mac's apps to the server. No DriverKit in here, so that
// test/speaker_test.cpp can run on the Mac itself.
#ifndef SpeakerFeed_h
#define SpeakerFeed_h
#include <stdint.h>

/// Stereo Float32 frames in, 16-bit frames out at the speaker's volume. The caller serialises the calls.
class SpeakerFeed
{
public:
    static constexpr uint32_t kChannels = 2;
    static constexpr uint64_t kFrames = 32768;
    /// When the server is further behind, it goes on with the last `kDelay` frames.
    static constexpr uint64_t kMaxDelay = 44100 / 5;
    static constexpr uint64_t kDelay = 44100 / 50;

    /// The device starts, and its time with it.
    void start() { started = true; }

    /// What Core Audio wrote for the device's time `time` onwards, in `in`, a ring of `inFrames` frames.
    void write(uint64_t time, uint32_t frames, const float * in, uint64_t inFrames)
    {
        // Core Audio may write the end of the last part again, but a gap would repeat old sound.
        uint64_t to = time + offset;
        if (started || to > written || written - to > inFrames) {
            started = false;
            offset = written - time;
            to = written;
        }
        for (uint32_t i = 0; i < frames; i++) {
            const float * from = &in[(time + i) % inFrames * kChannels];
            float * slot = &ring[(to + i) % kFrames * kChannels];
            slot[0] = from[0];
            slot[1] = from[1];
        }
        if (to + frames > written) {
            written = to + frames;
        }
    }

    /// Up to `frames` frames that weren't read yet; how many there were. `volume` is the slider, 0 to 1.
    uint32_t read(int16_t * out, uint32_t frames, float volume)
    {
        if (written - position > kMaxDelay) {
            position = written - kDelay;
        }
        if (frames > written - position) {
            frames = (uint32_t)(written - position);
        }
        // Closer to how loud it sounds than a straight line. In steps so small that a change doesn't click.
        float target = volume * volume;
        float step = frames > 0 ? (target - gain) / frames : 0;
        for (uint32_t i = 0; i < frames; i++, position++) {
            gain += step;
            const float * from = &ring[position % kFrames * kChannels];
            out[i * kChannels] = sample(from[0] * gain);
            out[i * kChannels + 1] = sample(from[1] * gain);
        }
        if (frames > 0) {
            gain = target;
        }
        return frames;
    }

    /// Forget what wasn't read.
    void clear() { position = written; }

private:
    static int16_t sample(float value)
    {
        value *= 32767;
        // Written so that something that isn't a number becomes silence.
        return value >= 32767 ? 32767 : value <= -32767 ? -32767 : value == value ? (int16_t)value : 0;
    }

    float ring[kFrames * kChannels] = {};
    uint64_t written = 0;
    uint64_t position = 0;
    uint64_t offset = 0;
    float gain = 0;
    bool started = true;
};

#endif
