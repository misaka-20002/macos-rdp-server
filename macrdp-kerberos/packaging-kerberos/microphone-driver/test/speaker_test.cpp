// clang++ -std=c++20 test/speaker_test.cpp -o /tmp/speaker_test && /tmp/speaker_test   (build.sh runs it)
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <vector>
#include "../SpeakerFeed.h"

static const uint64_t kIn = 16384;
static std::vector<float> in(kIn * 2);
static int next = 1;

#define CHECK(what) \
    do { if (!(what)) { fprintf(stderr, "speaker_test.cpp:%d: %s\n", __LINE__, #what); exit(1); } } while (0)

/// `frames` frames counting up, the right channel negated.
static void play(SpeakerFeed & feed, uint64_t time, uint32_t frames)
{
    for (uint32_t i = 0; i < frames; i++, next = next == 30000 ? 1 : next + 1) {
        in[(time + i) % kIn * 2] = (next + 0.5f) / 32767;
        in[(time + i) % kIn * 2 + 1] = -(next + 0.5f) / 32767;
    }
    feed.write(time, frames, in.data(), kIn);
}

static std::vector<int> hear(SpeakerFeed & feed, uint32_t frames, float volume = 1)
{
    std::vector<int16_t> out(frames * 2);
    uint32_t count = feed.read(out.data(), frames, volume);
    std::vector<int> heard;
    for (uint32_t i = 0; i < count; i++) {
        CHECK(out[i * 2 + 1] == -out[i * 2]);
        heard.push_back(out[i * 2]);
    }
    return heard;
}

int main()
{
    static SpeakerFeed feed;
    CHECK(hear(feed, 1024).empty());
    uint64_t time = 5000;
    play(feed, time, 512);
    time += 512;
    CHECK(hear(feed, 1024).size() == 512); // the volume rises from 0 in here

    // Every frame once, in order, over many turns of both rings.
    int last = next - 1;
    for (int i = 0; i < 500; i++, time += 512) {
        play(feed, time, 512);
        for (uint32_t part : {300, 1024}) {
            for (int sample : hear(feed, part)) {
                CHECK(sample == (last == 30000 ? 1 : last + 1));
                last = sample;
            }
        }
    }
    CHECK(last == next - 1 || (last == 30000 && next == 1));

    // The end of the last part written again is heard once.
    next = 1;
    play(feed, time, 512);
    next = 257;
    play(feed, time + 256, 512);
    auto heard = hear(feed, 1024);
    CHECK(heard.size() == 768 && heard.front() == 1 && heard.back() == 768);

    // The device stops and starts again at time 0, and later skips some time: no gap and nothing old.
    feed.start();
    play(feed, 0, 100);
    play(feed, 100 + 40000, 100);
    heard = hear(feed, 1024);
    CHECK(heard.size() == 200 && heard.front() == 769 && heard.back() == 968);

    // Half the slider is a quarter of the sound, and 0 is silence.
    feed.start();
    next = 20000;
    play(feed, 0, 512);
    hear(feed, 512, 0.5f);
    play(feed, 512, 1);
    CHECK(std::abs(hear(feed, 1, 0.5f)[0] - 20512 / 4) <= 1);
    play(feed, 513, 512);
    hear(feed, 512, 0);
    play(feed, 1025, 1);
    CHECK(hear(feed, 1, 0)[0] == 0);

    // A server that was held up goes on with the newest sound.
    feed.start();
    next = 1;
    play(feed, 0, 10000);
    hear(feed, 1);
    CHECK(hear(feed, 1024).size() == SpeakerFeed::kDelay - 1);
    play(feed, 10000, 100);
    feed.clear();
    CHECK(hear(feed, 1024).empty());

    // Too loud, or not a number.
    float odd[] = {2, -2, NAN, NAN};
    feed.start();
    feed.write(0, 2, odd, 2);
    int16_t out[4];
    CHECK(feed.read(out, 2, 1) == 2);
    CHECK(out[2] == 0 && out[3] == 0);
    feed.write(2, 2, odd, 2);
    CHECK(feed.read(out, 2, 1) == 2 && out[0] == 32767 && out[1] == -32767);
    puts("speaker feed: ok");
}
