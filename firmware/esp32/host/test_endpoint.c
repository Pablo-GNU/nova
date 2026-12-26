#include "nova/endpoint.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#define RATE 16000u
#define BLOCK 320u
#define MAX_SAMPLES (14u * RATE)

static int16_t audio[MAX_SAMPLES];
static uint32_t random_state;
static int failures;

static int noise(void)
{
    random_state = random_state * 1664525u + 1013904223u;
    return (int)(random_state >> 16) - 32768;
}

static void signal_blocks(unsigned first, unsigned end, int background, int voice, int dc)
{
    static const int envelope[] = {100, 80, 55, 30, 55, 85, 100, 70, 40, 65};
    for (unsigned b = first; b < end; b++) {
        for (unsigned i = 0; i < BLOCK; i++) {
            int value = noise() * background / 32768;
            if (voice) {
                value += (int)((int64_t)noise() * voice * envelope[(b - first) % 10] / 3276800);
            }
            value += dc;
            if (value > 32767) {
                value = 32767;
            }
            if (value < -32768) {
                value = -32768;
            }
            audio[b * BLOCK + i] = (int16_t)value;
        }
    }
}

static void print_energy_ratio(const char *name, unsigned first, unsigned end)
{
    uint64_t minimum = UINT64_MAX;
    uint64_t maximum = 0;
    for (unsigned b = first; b < end; b++) {
        int64_t sum = 0;
        uint64_t squares = 0;
        for (unsigned i = 0; i < BLOCK; i++) {
            int64_t value = audio[b * BLOCK + i];
            sum += value;
            squares += (uint64_t)(value * value);
        }
        uint64_t energy = (squares * BLOCK - (uint64_t)(sum * sum)) / (BLOCK * BLOCK);
        if (energy < minimum) {
            minimum = energy;
        }
        if (energy > maximum) {
            maximum = energy;
        }
    }
    printf("%s energy range %llu..%llu, ratio x1000 %llu\n", name,
           (unsigned long long)minimum, (unsigned long long)maximum,
           (unsigned long long)(minimum ? maximum * 1000 / minimum : 0));
}

static size_t run(size_t length, size_t chunk, nova_endpoint_result *result)
{
    nova_endpoint_t endpoint;
    nova_endpoint_reset(&endpoint);
    for (size_t pos = 0; pos < length;) {
        size_t n = length - pos < chunk ? length - pos : chunk;
        nova_endpoint_t before = endpoint;
        *result = nova_endpoint_feed(&endpoint, audio + pos, n);
        if (*result != NOVA_ENDPOINT_CONTINUE) {
            for (size_t i = 0; i < n; i++) {
                if (nova_endpoint_feed(&before, audio + pos + i, 1) != NOVA_ENDPOINT_CONTINUE) {
                    return pos + i + 1;
                }
            }
        }
        pos += n;
    }
    return 0;
}

static void check(const char *name, nova_endpoint_result expected, unsigned last_speech,
                  size_t length, size_t earliest, size_t latest)
{
    static const size_t chunks[] = {1, 7, 320, 321, 4096};
    size_t first = 0;
    for (size_t i = 0; i < sizeof chunks / sizeof chunks[0]; i++) {
        nova_endpoint_result result = NOVA_ENDPOINT_CONTINUE;
        size_t at = run(length, chunks[i], &result);
        if (result != expected || (expected != NOVA_ENDPOINT_CONTINUE &&
            (at < earliest || at > latest)) || (i && at != first)) {
            fprintf(stderr, "%s chunk %zu: result %d at %zu expected %d [%zu,%zu]\n",
                    name, chunks[i], result, at, expected, earliest, latest);
            failures++;
        }
        if (!i) {
            first = at;
        }
    }
    printf("%s: %zu ms, delay %ld ms\n", name, first / 16,
           first ? (long)(first / 16) - (long)last_speech * 20 : -1L);
}

static void test_listen_limits(void)
{
    nova_endpoint_t endpoint;
    signal_blocks(0, 350, 0, 0, 0);
    nova_endpoint_start(&endpoint, 3000);
    if (nova_endpoint_feed(&endpoint, audio, 149 * BLOCK) != NOVA_ENDPOINT_CONTINUE ||
        nova_endpoint_feed(&endpoint, audio, BLOCK) != NOVA_ENDPOINT_NOTHING) {
        fprintf(stderr, "follow-up silence must end at 3 seconds\n");
        failures++;
    }
    nova_endpoint_start(&endpoint, 6000);
    if (nova_endpoint_feed(&endpoint, audio, 299 * BLOCK) != NOVA_ENDPOINT_CONTINUE ||
        nova_endpoint_feed(&endpoint, audio, BLOCK) != NOVA_ENDPOINT_NOTHING) {
        fprintf(stderr, "ordinary silence must end at 6 seconds\n");
        failures++;
    }
    nova_endpoint_start(&endpoint, 3000);
    nova_endpoint_reset(&endpoint);
    if (nova_endpoint_feed(&endpoint, audio, 299 * BLOCK) != NOVA_ENDPOINT_CONTINUE ||
        nova_endpoint_feed(&endpoint, audio, BLOCK) != NOVA_ENDPOINT_NOTHING) {
        fprintf(stderr, "reset must restore the 6 second limit\n");
        failures++;
    }
    signal_blocks(0, 140, 25, 0, 0);
    signal_blocks(140, 190, 25, 240, 0);
    signal_blocks(190, 270, 25, 0, 0);
    nova_endpoint_start(&endpoint, 3000);
    if (nova_endpoint_feed(&endpoint, audio, 190 * BLOCK) != NOVA_ENDPOINT_CONTINUE ||
        nova_endpoint_feed(&endpoint, audio + 190 * BLOCK, 80 * BLOCK) != NOVA_ENDPOINT_HEARD) {
        fprintf(stderr, "follow-up speech starting at 2.8 seconds must finish normally\n");
        failures++;
    }
}

static void test_diagnostics(void)
{
    nova_endpoint_t endpoint;
    int16_t block[BLOCK];
    nova_endpoint_stats stats;
    nova_endpoint_start(&endpoint, 6000);
    nova_endpoint_get_stats(&endpoint, &stats);
    if (stats.blocks != 0 || stats.loud != 0 || stats.started_ms != -1 ||
        stats.floor_rms != 10 || stats.peak_rms != 0)
    {
        failures++;
    }
    for (unsigned b = 0; b < 10; b++)
    {
        int amplitude = b & 1 ? 200 : 100;
        for (unsigned i = 0; i < BLOCK; i++)
        {
            block[i] = i & 1 ? amplitude : -amplitude;
        }
        if (nova_endpoint_feed(&endpoint, block, BLOCK) != NOVA_ENDPOINT_CONTINUE)
        {
            failures++;
        }
    }
    nova_endpoint_get_stats(&endpoint, &stats);
    if (stats.blocks != 10 || stats.loud != 10 || stats.started_ms != 200 ||
        stats.floor_rms != 10 || stats.peak_rms != 200)
    {
        fprintf(stderr, "diagnostic counters or RMS values incorrect\n");
        failures++;
    }
    nova_endpoint_start(&endpoint, 6000);
    for (unsigned i = 0; i < BLOCK; i++)
    {
        block[i] = 0;
    }
    for (unsigned b = 0; b < 300; b++)
    {
        nova_endpoint_result result = nova_endpoint_feed(&endpoint, block, BLOCK);
        if (result != (b == 299 ? NOVA_ENDPOINT_NOTHING : NOVA_ENDPOINT_CONTINUE))
        {
            failures++;
        }
    }
    nova_endpoint_get_stats(&endpoint, &stats);
    if (stats.blocks != 300 || stats.loud != 0 || stats.started_ms != -1 ||
        stats.peak_rms != 0)
    {
        failures++;
    }
}

int main(void)
{
    nova_endpoint_t endpoint;
    test_diagnostics();
    test_listen_limits();
    random_state = 1;
    signal_blocks(0, 350, 0, 0, 0);
    check("silence", NOVA_ENDPOINT_NOTHING, 0, 350 * BLOCK, 6 * RATE, 6 * RATE);
    signal_blocks(0, 20, 25, 0, 0);
    signal_blocks(20, 70, 25, 240, 0);
    signal_blocks(70, 150, 25, 0, 0);
    check("quiet voice", NOVA_ENDPOINT_HEARD, 70, 150 * BLOCK, 130 * BLOCK, 135 * BLOCK);
    signal_blocks(0, 20, 25, 0, 0);
    signal_blocks(20, 70, 25, 3000, 0);
    signal_blocks(70, 150, 25, 0, 0);
    check("loud voice", NOVA_ENDPOINT_HEARD, 70, 150 * BLOCK, 130 * BLOCK, 135 * BLOCK);
    signal_blocks(0, 50, 25, 240, 0);
    signal_blocks(50, 130, 25, 0, 0);
    check("immediate speech", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK, 110 * BLOCK, 115 * BLOCK);
    signal_blocks(0, 50, 25, 240, 0);
    signal_blocks(50, 85, 25, 0, 0);
    signal_blocks(85, 135, 25, 240, 0);
    signal_blocks(135, 215, 25, 0, 0);
    check("pause", NOVA_ENDPOINT_HEARD, 135, 215 * BLOCK, 195 * BLOCK, 200 * BLOCK);
    signal_blocks(0, 350, 25, 0, 0);
    for (unsigned i = 0; i < 320; i++) {
        audio[25 * BLOCK + i] = i & 1 ? 3000 : -3000;
    }
    for (unsigned i = 0; i < 320; i++) {
        audio[50 * BLOCK + i] = i & 1 ? 1500 : -1500;
    }
    check("click and tap", NOVA_ENDPOINT_NOTHING, 0, 350 * BLOCK, 6 * RATE, 6 * RATE);
    signal_blocks(0, 350, 180, 0, 0);
    check("fan", NOVA_ENDPOINT_NOTHING, 0, 350 * BLOCK, 6 * RATE, 6 * RATE);
    signal_blocks(0, 75, 180, 0, 0);
    signal_blocks(75, 125, 180, 600, 0);
    signal_blocks(125, 205, 180, 0, 0);
    check("speech over fan", NOVA_ENDPOINT_HEARD, 125, 205 * BLOCK, 185 * BLOCK, 190 * BLOCK);
    signal_blocks(0, 500, 25, 240, 0);
    check("continuous speech", NOVA_ENDPOINT_CONTINUE, 0, 500 * BLOCK, 0, 0);
    signal_blocks(500, 580, 25, 0, 0);
    check("continuous speech end", NOVA_ENDPOINT_HEARD, 500, 580 * BLOCK,
          560 * BLOCK, 565 * BLOCK);
    signal_blocks(0, 20, 25, 0, 10000);
    signal_blocks(20, 70, 25, 240, 10000);
    signal_blocks(70, 150, 25, 0, 10000);
    check("dc offset", NOVA_ENDPOINT_HEARD, 70, 150 * BLOCK, 130 * BLOCK, 135 * BLOCK);
    signal_blocks(0, 50, 0, 45000, 0);
    audio[10 * BLOCK] = -32768;
    audio[10 * BLOCK + 1] = 32767;
    signal_blocks(50, 130, 0, 0, 0);
    check("full scale", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK, 110 * BLOCK, 115 * BLOCK);
    signal_blocks(0, 40, 25, 1100, 0);
    signal_blocks(40, 50, 25, 370, 0);
    for (unsigned b = 50; b < 130; b++) {
        signal_blocks(b, b + 1, b & 1 ? 18 : 43, 0, 0);
    }
    print_energy_ratio("measured room", 50, 110);
    check("measured room after voice", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK,
          110 * BLOCK, 115 * BLOCK);
    for (unsigned b = 0; b < 350; b++) {
        signal_blocks(b, b + 1, b & 1 ? 18 : 43, 0, 0);
    }
    check("measured room alone", NOVA_ENDPOINT_NOTHING, 0, 350 * BLOCK,
          300 * BLOCK, 300 * BLOCK);
    signal_blocks(0, 50, 104, 1200, 0);
    signal_blocks(50, 130, 104, 0, 0);
    print_energy_ratio("fan rms 60", 50, 110);
    check("immediate over fan rms 60", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK,
          110 * BLOCK, 120 * BLOCK);
    signal_blocks(0, 50, 260, 2400, 0);
    signal_blocks(50, 130, 260, 0, 0);
    print_energy_ratio("fan rms 150", 50, 110);
    check("immediate over fan rms 150", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK,
          110 * BLOCK, 120 * BLOCK);
    signal_blocks(0, 50, 104, 1200, 0);
    for (unsigned b = 50; b < 130; b++) {
        signal_blocks(b, b + 1, 104 + (int)(b - 50) * 31 / 80, 0, 0);
    }
    print_energy_ratio("drifting fan", 50, 110);
    check("drifting fan", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK, 110 * BLOCK, 120 * BLOCK);
    signal_blocks(0, 25, 25, 1200, 0);
    signal_blocks(25, 50, 104, 1200, 0);
    signal_blocks(50, 130, 104, 0, 0);
    check("fan starts during speech", NOVA_ENDPOINT_HEARD, 50, 130 * BLOCK,
          110 * BLOCK, 120 * BLOCK);
    signal_blocks(0, 50, 104, 1200, 0);
    signal_blocks(50, 85, 104, 0, 0);
    signal_blocks(85, 135, 104, 1200, 0);
    signal_blocks(135, 215, 104, 0, 0);
    check("pause over fan", NOVA_ENDPOINT_HEARD, 135, 215 * BLOCK,
          195 * BLOCK, 205 * BLOCK);
    signal_blocks(0, 500, 104, 1200, 0);
    check("continuous over fan", NOVA_ENDPOINT_CONTINUE, 0, 500 * BLOCK, 0, 0);
    signal_blocks(500, 580, 104, 0, 0);
    check("continuous over fan end", NOVA_ENDPOINT_HEARD, 500, 580 * BLOCK,
          560 * BLOCK, 570 * BLOCK);
    signal_blocks(0, 40, 104, 1200, 0);
    for (unsigned b = 40; b < 90; b++) {
        for (unsigned i = 0; i < BLOCK; i++) {
            int phase = (int)(i % 32);
            int triangle = phase < 16 ? phase * 2 - 15 : 47 - phase * 2;
            audio[b * BLOCK + i] = (int16_t)(triangle * 75 + noise() * 104 / 32768);
        }
    }
    signal_blocks(90, 130, 104, 1200, 0);
    signal_blocks(130, 210, 104, 0, 0);
    check("one-second vowel", NOVA_ENDPOINT_HEARD, 130, 210 * BLOCK,
          190 * BLOCK, 200 * BLOCK);
    nova_endpoint_reset(&endpoint);
    signal_blocks(0, 350, 0, 0, 0);
    if (nova_endpoint_feed(&endpoint, audio, 350 * BLOCK) != NOVA_ENDPOINT_NOTHING ||
        nova_endpoint_feed(&endpoint, audio, 1) != NOVA_ENDPOINT_NOTHING) {
        failures++;
    }
    nova_endpoint_reset(&endpoint);
    if (nova_endpoint_feed(&endpoint, audio, 1) != NOVA_ENDPOINT_CONTINUE) {
        failures++;
    }
    signal_blocks(0, 50, 25, 240, 0);
    signal_blocks(50, 130, 25, 0, 0);
    nova_endpoint_reset(&endpoint);
    if (nova_endpoint_feed(&endpoint, audio, 130 * BLOCK) != NOVA_ENDPOINT_HEARD ||
        nova_endpoint_feed(&endpoint, audio, 1) != NOVA_ENDPOINT_HEARD) {
        failures++;
    }
    nova_endpoint_reset(&endpoint);
    if (nova_endpoint_feed(&endpoint, audio, 1) != NOVA_ENDPOINT_CONTINUE) {
        failures++;
    }
    printf("sticky/reset: %s\n", failures ? "check failures above" : "pass");
    return failures ? 1 : 0;
}
