#include "ui/audio_buf.h"
#include <limits.h>
#include <string.h>

void audio_stereo_to_mono(int16_t *out, const int16_t *in, size_t frames)
{
    for (size_t i = 0; i < frames; i++) out[i] = in[2 * i];
}

void audio_mono_to_stereo(int16_t *out, const int16_t *in, size_t frames)
{
    for (size_t i = 0; i < frames; i++) {
        out[2 * i] = in[i];
        out[2 * i + 1] = in[i];
    }
}

int audio_ring_init(audio_ring *ring, int16_t *storage, size_t capacity)
{
    if (!ring || !storage || !capacity || capacity > UINT32_MAX / 2) return 0;
    ring->storage = storage;
    ring->capacity = (uint32_t)capacity;
    atomic_init(&ring->read_index, 0);
    atomic_init(&ring->write_index, 0);
    atomic_init(&ring->overflow, 0);
    return 1;
}

static uint32_t distance(uint32_t write, uint32_t read, uint32_t capacity)
{
    uint32_t period = capacity * 2;
    return write >= read ? write - read : period - read + write;
}

static uint32_t advance(uint32_t index, uint32_t amount, uint32_t capacity)
{
    uint32_t period = capacity * 2;
    return amount >= period - index ? amount - (period - index) : index + amount;
}

size_t audio_ring_count(const audio_ring *ring)
{
    for (;;) {
        uint32_t read = atomic_load_explicit(&ring->read_index, memory_order_acquire);
        uint32_t write = atomic_load_explicit(&ring->write_index, memory_order_acquire);
        uint32_t check = atomic_load_explicit(&ring->read_index, memory_order_acquire);
        uint32_t count = distance(write, read, ring->capacity);
        if (read == check && count <= ring->capacity) return count;
    }
}

size_t audio_ring_write(audio_ring *ring, const int16_t *samples, size_t count)
{
    uint32_t write = atomic_load_explicit(&ring->write_index, memory_order_relaxed);
    uint32_t read = atomic_load_explicit(&ring->read_index, memory_order_acquire);
    uint32_t room = ring->capacity - distance(write, read, ring->capacity);
    size_t accepted = count < room ? count : room;
    if (accepted) {
        size_t position = write % ring->capacity;
        size_t first = ring->capacity - position;
        if (first > accepted) first = accepted;
        memcpy(ring->storage + position, samples, first * sizeof(*samples));
        if (accepted > first)
            memcpy(ring->storage, samples + first, (accepted - first) * sizeof(*samples));
    }
    atomic_store_explicit(&ring->write_index, advance(write, (uint32_t)accepted, ring->capacity),
                          memory_order_release);
    size_t rejected = count - accepted;
    if (rejected) {
        uint32_t increment = rejected > UINT32_MAX ? UINT32_MAX : (uint32_t)rejected;
        atomic_fetch_add_explicit(&ring->overflow, increment, memory_order_relaxed);
    }
    return accepted;
}

size_t audio_ring_read(audio_ring *ring, int16_t *samples, size_t count)
{
    uint32_t read = atomic_load_explicit(&ring->read_index, memory_order_relaxed);
    uint32_t write = atomic_load_explicit(&ring->write_index, memory_order_acquire);
    uint32_t available = distance(write, read, ring->capacity);
    size_t taken = count < available ? count : available;
    if (taken) {
        size_t position = read % ring->capacity;
        size_t first = ring->capacity - position;
        if (first > taken) first = taken;
        memcpy(samples, ring->storage + position, first * sizeof(*samples));
        if (taken > first)
            memcpy(samples + first, ring->storage, (taken - first) * sizeof(*samples));
    }
    atomic_store_explicit(&ring->read_index, advance(read, (uint32_t)taken, ring->capacity),
                          memory_order_release);
    return taken;
}

uint32_t audio_ring_overflow(const audio_ring *ring)
{
    return atomic_load_explicit(&ring->overflow, memory_order_relaxed);
}

void audio_playback_init(audio_playback *playback, audio_ring *ring, size_t prebuffer)
{
    playback->ring = ring;
    playback->prebuffer = prebuffer;
    playback->started = 0;
    playback->drained_reported = 0;
    atomic_init(&playback->ended, 0);
    atomic_init(&playback->drained, 0);
    atomic_init(&playback->underruns, 0);
}

void audio_playback_end(audio_playback *playback)
{
    atomic_store_explicit(&playback->ended, 1, memory_order_release);
}

size_t audio_playback_render(audio_playback *playback, int16_t *out, size_t count)
{
    memset(out, 0, count * sizeof *out);
    int ended = atomic_load_explicit(&playback->ended, memory_order_acquire);
    if (!playback->started && (ended || audio_ring_count(playback->ring) >= playback->prebuffer)) {
        playback->started = 1;
    }
    if (!playback->started) return 0;
    size_t taken = audio_ring_read(playback->ring, out, count);
    if (taken < count && !ended) {
        atomic_fetch_add_explicit(&playback->underruns, 1, memory_order_relaxed);
    }
    if (ended && audio_ring_count(playback->ring) == 0 && !playback->drained_reported) {
        playback->drained_reported = 1;
        atomic_store_explicit(&playback->drained, 1, memory_order_release);
    }
    return taken;
}

int audio_playback_drained(audio_playback *playback)
{
    return atomic_exchange_explicit(&playback->drained, 0, memory_order_acq_rel);
}

uint32_t audio_playback_underruns(const audio_playback *playback)
{
    return atomic_load_explicit(&playback->underruns, memory_order_relaxed);
}

static uint32_t square_root(uint64_t value)
{
    uint64_t bit = (uint64_t)1 << 62;
    uint64_t result = 0;
    while (bit > value) bit >>= 2;
    while (bit) {
        if (value >= result + bit) {
            value -= result + bit;
            result = (result >> 1) + bit;
        } else {
            result >>= 1;
        }
        bit >>= 2;
    }
    return (uint32_t)result;
}

unsigned audio_meter(const int16_t *samples, size_t count, unsigned *peak, unsigned *rms)
{
    uint64_t sum = 0;
    unsigned max = 0;
    for (size_t i = 0; i < count; i++) {
        int32_t sample = samples[i];
        unsigned magnitude = sample < 0 ? (unsigned)-sample : (unsigned)sample;
        if (magnitude > max) max = magnitude;
        sum += (uint64_t)magnitude * magnitude;
    }
    unsigned root = count ? square_root(sum / count) : 0;
    if (peak) *peak = max;
    if (rms) *rms = root;
    if (root <= 8) return 0;
    unsigned exponent = 0;
    unsigned base = 1;
    while (base <= root / 2) {
        base *= 2;
        exponent++;
    }
    unsigned fixed = (exponent - 3) * 256u + (root - base) * 256u / base;
    unsigned level = (fixed * 100u + 1536u) / 3072u;
    return level > 100 ? 100 : level;
}

uint32_t audio_normalize_gain(const int16_t *samples, size_t count)
{
    unsigned peak = 0;
    unsigned rms = 0;
    (void)audio_meter(samples, count, &peak, &rms);
    if (!peak) return 32768;
    uint32_t gain = (uint32_t)((uint64_t)22937u * 32768u / peak);
    if (gain > 32768 && (peak <= 128 || rms <= 20 || peak < rms * 5u)) return 32768;
    return gain > 24u * 32768u ? 24u * 32768u : gain;
}

int16_t audio_gain_q15(int16_t sample, uint32_t gain)
{
    int64_t value = (int64_t)sample * gain / 32768;
    if (value > INT16_MAX) value = INT16_MAX;
    if (value < INT16_MIN) value = INT16_MIN;
    return (int16_t)value;
}

int16_t audio_gain_volume(int16_t sample, unsigned volume)
{
    if (volume > 100) volume = 100;
    uint32_t gain = volume * volume * 32768u / 10000u;
    return audio_gain_q15(sample, gain);
}
