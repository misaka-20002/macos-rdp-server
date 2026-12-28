// clang++ -std=c++20 test/feed_test.cpp -o /tmp/feed_test && /tmp/feed_test   (build.sh runs it)
#include <cstdio>
#include <cstdlib>
#include <vector>
#include "../MicrophoneFeed.h"

static const uint64_t kOut = 16384;
static std::vector<float> out(kOut * 2);
static int16_t next = 1;

#define CHECK(what) \
    do { if (!(what)) { fprintf(stderr, "feed_test.cpp:%d: %s\n", __LINE__, #what); exit(1); } } while (0)

/// `frames` frames counting up, the right channel negated.
static void send(MicrophoneFeed & feed, uint32_t frames)
{
    std::vector<int16_t> samples;
    for (uint32_t i = 0; i < frames; i++, next = next == 32767 ? 1 : next + 1) {
        samples.push_back(next);
        samples.push_back(-next);
    }
    feed.write(samples.data(), frames);
}

static std::vector<int> hear(MicrophoneFeed & feed, uint64_t time, uint32_t frames)
{
    feed.read(time, frames, out.data(), kOut);
    std::vector<int> heard;
    for (uint32_t i = 0; i < frames; i++) {
        float * slot = &out[(time + i) % kOut * 2];
        CHECK(slot[1] == -slot[0]);
        heard.push_back((int)(slot[0] * 32768));
    }
    return heard;
}

static bool silent(const std::vector<int> & heard)
{
    for (int sample : heard) if (sample != 0) return false;
    return true;
}

int main()
{
    static MicrophoneFeed feed;
    uint64_t time = 1000000; // the device can run for long before a session
    CHECK(silent(hear(feed, time, 512)));

    // In step: every frame once, in order, with the reserve in between.
    int last = 0;
    for (int i = 0; i < 400; i++, time += 441) {
        send(feed, 441);
        for (int sample : hear(feed, time, 441)) {
            CHECK(sample == 0 ? last == 0 : last == 0 || sample == (last == 32767 ? 1 : last + 1));
            if (sample != 0) last = sample;
        }
    }
    CHECK(last != 0);
    // Another app, same time: same sound, also with another buffer size.
    auto one = hear(feed, time - 441, 441);
    auto two = hear(feed, time - 200, 200);
    for (int i = 0; i < 200; i++) CHECK(one[241 + i] == two[i]);

    // The client stops: silence soon, and nothing repeats when it goes on.
    for (int i = 0; i < 10; i++, time += 441) hear(feed, time, 441);
    CHECK(silent(hear(feed, time, 441)));
    int resumed = next;
    bool any = false;
    for (int i = 0; i < 20; i++, time += 441) {
        send(feed, 441);
        for (int sample : hear(feed, time, 441)) {
            CHECK(sample == 0 || sample >= resumed);
            any |= sample != 0;
        }
    }
    CHECK(any);

    // A burst after a network stall is skipped, not played late.
    send(feed, 20000);
    auto late = hear(feed, time, 441);
    CHECK(next - 1 - late.back() == (int)MicrophoneFeed::kDelay);

    // The end of a session: nothing of it remains.
    feed.clear();
    for (int i = 0; i < 20; i++, time += 441) CHECK(silent(hear(feed, time, 441)));
    puts("microphone feed: ok");
}
