#include "nova/endpoint.h"

#include <string.h>

#define BLOCK_SAMPLES 320u
#define STARTUP_BLOCKS 5u
#define START_WINDOW_BLOCKS 10u
#define START_LOUD_BLOCKS 5u
#define END_SILENCE_BLOCKS 60u
#define DEFAULT_NO_SPEECH_MS 6000u
#define BLOCK_MS 20u
#define INITIAL_FLOOR_ENERGY 100u
/* Board room RMS 10.1-24.2, peaks 132; voice RMS 302-515, final block 150. */
#define MIN_START_ENERGY 2500u
#define MIN_STAY_ENERGY 1225u
#define START_FLOOR_MULTIPLIER 2u
#define STAY_FLOOR_NUMERATOR 3u
#define STAY_FLOOR_DENOMINATOR 2u
#define MODULATION_RATIO 2u
#define STEADY_ENERGY_RATIO 4u
#define STABLE_BLOCKS 10u
#define STABLE_RATIO_NUMERATOR 3u
#define STABLE_RATIO_DENOMINATOR 2u
#define FLOOR_UP_DIVISOR 32u
#define FLOOR_DOWN_DIVISOR 8u

void nova_endpoint_start(nova_endpoint_t *endpoint, uint32_t no_speech_ms)
{
    memset(endpoint, 0, sizeof *endpoint);
    endpoint->floor = INITIAL_FLOOR_ENERGY;
    endpoint->no_speech_blocks = no_speech_ms / BLOCK_MS + (no_speech_ms % BLOCK_MS != 0);
}

static uint32_t integer_sqrt(uint64_t value)
{
    uint64_t result = 0;
    uint64_t bit = (uint64_t)1 << 62;
    while (bit > value)
    {
        bit >>= 2;
    }
    while (bit)
    {
        if (value >= result + bit)
        {
            value -= result + bit;
            result = (result >> 1) + bit;
        }
        else
        {
            result >>= 1;
        }
        bit >>= 2;
    }
    return (uint32_t)result;
}

void nova_endpoint_get_stats(const nova_endpoint_t *endpoint, nova_endpoint_stats *stats)
{
    stats->blocks = endpoint->blocks;
    stats->loud = endpoint->diagnostic_loud;
    stats->started_ms = endpoint->diagnostic_started_block ?
        (int32_t)(endpoint->diagnostic_started_block * BLOCK_MS) : -1;
    stats->floor_rms = integer_sqrt(endpoint->floor);
    stats->peak_rms = integer_sqrt(endpoint->diagnostic_peak_energy);
}

void nova_endpoint_reset(nova_endpoint_t *endpoint)
{
    nova_endpoint_start(endpoint, DEFAULT_NO_SPEECH_MS);
}

static int steady(nova_endpoint_t *endpoint, uint32_t energy)
{
    endpoint->recent_energy[endpoint->recent_next] = energy;
    endpoint->recent_next = (endpoint->recent_next + 1u) % END_SILENCE_BLOCKS;
    if (endpoint->recent_count < END_SILENCE_BLOCKS) {
        endpoint->recent_count++;
    }
    if (endpoint->recent_count < END_SILENCE_BLOCKS) {
        return 0;
    }
    uint32_t minimum = UINT32_MAX;
    uint32_t maximum = 0;
    for (unsigned i = 0; i < END_SILENCE_BLOCKS; i++) {
        uint32_t value = endpoint->recent_energy[i];
        if (value < minimum) {
            minimum = value;
        }
        if (value > maximum) {
            maximum = value;
        }
    }
    return (uint64_t)maximum <= (uint64_t)minimum * STEADY_ENERGY_RATIO;
}

static void process_block(nova_endpoint_t *endpoint)
{
    uint64_t energy = (endpoint->squares * BLOCK_SAMPLES -
                       (uint64_t)(endpoint->sum * endpoint->sum)) /
                      (BLOCK_SAMPLES * BLOCK_SAMPLES);
    uint64_t threshold;
    uint64_t start_threshold = endpoint->floor * START_FLOOR_MULTIPLIER;
    if (start_threshold < MIN_START_ENERGY)
    {
        start_threshold = MIN_START_ENERGY;
    }
    if (energy >= start_threshold)
    {
        endpoint->diagnostic_loud++;
    }
    if (energy > endpoint->diagnostic_peak_energy)
    {
        endpoint->diagnostic_peak_energy = (uint32_t)energy;
    }
    endpoint->blocks++;
    if (endpoint->blocks <= STARTUP_BLOCKS) {
        return;
    }
    if (endpoint->started) {
        threshold = endpoint->floor * STAY_FLOOR_NUMERATOR / STAY_FLOOR_DENOMINATOR;
        if (threshold < MIN_STAY_ENERGY) {
            threshold = MIN_STAY_ENERGY;
        }
        if (energy >= threshold) {
            endpoint->silence = 0;
        } else {
            endpoint->silence++;
        }
        if (steady(endpoint, (uint32_t)energy) || endpoint->silence >= END_SILENCE_BLOCKS) {
            endpoint->result = NOVA_ENDPOINT_HEARD;
        }
        return;
    }
    threshold = endpoint->floor * START_FLOOR_MULTIPLIER;
    if (threshold < MIN_START_ENERGY) {
        threshold = MIN_START_ENERGY;
    }
    endpoint->history = (endpoint->history << 1) & ((1u << START_WINDOW_BLOCKS) - 1u);
    if (energy >= threshold) {
        endpoint->history |= 1u;
    }
    endpoint->energies[(endpoint->blocks - STARTUP_BLOCKS - 1u) % START_WINDOW_BLOCKS] =
        (uint32_t)energy;
    unsigned loud = 0;
    uint32_t minimum = UINT32_MAX;
    uint32_t maximum = 0;
    for (unsigned i = 0; i < START_WINDOW_BLOCKS; i++) {
        if (endpoint->history & (1u << i)) {
            unsigned slot = (endpoint->blocks - STARTUP_BLOCKS - 1u - i) % START_WINDOW_BLOCKS;
            uint32_t value = endpoint->energies[slot];
            loud++;
            if (value < minimum) {
                minimum = value;
            }
            if (value > maximum) {
                maximum = value;
            }
        }
    }
    if (loud >= START_LOUD_BLOCKS && (uint64_t)maximum >= (uint64_t)minimum * MODULATION_RATIO) {
        endpoint->started = 1;
        endpoint->diagnostic_started_block = endpoint->blocks;
        return;
    }
    if (energy * STABLE_RATIO_DENOMINATOR <=
            (uint64_t)endpoint->previous * STABLE_RATIO_NUMERATOR &&
        (uint64_t)endpoint->previous * STABLE_RATIO_DENOMINATOR <=
            energy * STABLE_RATIO_NUMERATOR) {
        if (endpoint->stable < STABLE_BLOCKS) {
            endpoint->stable++;
        }
    } else {
        endpoint->stable = 0;
    }
    endpoint->previous = (uint32_t)energy;
    /* Do not train on an immediate voice; only sustained steady loud energy becomes noise. */
    if (energy < threshold || endpoint->stable >= STABLE_BLOCKS) {
        if (energy > endpoint->floor) {
            endpoint->floor += (energy - endpoint->floor) / FLOOR_UP_DIVISOR;
        } else {
            endpoint->floor -= (endpoint->floor - energy) / FLOOR_DOWN_DIVISOR;
        }
    }
    if (endpoint->blocks >= endpoint->no_speech_blocks) {
        endpoint->result = NOVA_ENDPOINT_NOTHING;
    }
}

nova_endpoint_result nova_endpoint_feed(nova_endpoint_t *endpoint, const int16_t *samples,
                                        size_t count)
{
    for (size_t i = 0; i < count && endpoint->result == NOVA_ENDPOINT_CONTINUE; i++) {
        int64_t value = samples[i];
        endpoint->sum += value;
        endpoint->squares += (uint64_t)(value * value);
        endpoint->samples++;
        if (endpoint->samples == BLOCK_SAMPLES) {
            process_block(endpoint);
            endpoint->sum = 0;
            endpoint->squares = 0;
            endpoint->samples = 0;
        }
    }
    return endpoint->result;
}
