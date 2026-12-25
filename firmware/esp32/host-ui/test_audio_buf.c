#include "ui/audio_buf.h"
#include <assert.h>
#include <limits.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>

static int16_t long_storage[4000];
static int16_t long_samples[3200];
static int16_t concurrent_storage[257];
static audio_ring concurrent_ring;

static void *producer(void *arg)
{
    (void)arg;
    for (int i = 0; i < 50000; i++) {
        int16_t sample = (int16_t)(i % 30000);
        while (audio_ring_count(&concurrent_ring) == 257) sched_yield();
        assert(audio_ring_write(&concurrent_ring, &sample, 1) == 1);
    }
    return NULL;
}

static void test_concurrent(void)
{
    assert(audio_ring_init(&concurrent_ring, concurrent_storage, 257));
    pthread_t thread;
    assert(pthread_create(&thread, NULL, producer, NULL) == 0);
    for (int i = 0; i < 50000; i++) {
        int16_t sample;
        while (!audio_ring_read(&concurrent_ring, &sample, 1)) sched_yield();
        assert(sample == i % 30000);
    }
    assert(pthread_join(thread, NULL) == 0);
    assert(audio_ring_count(&concurrent_ring) == 0);
    assert(audio_ring_overflow(&concurrent_ring) == 0);
}

int main(void)
{
    int16_t stereo[] = {1, 9, -2, 8, 32767, -1};
    int16_t mono[8] = {0};
    int16_t output[12] = {0};
    audio_stereo_to_mono(mono, stereo, 3);
    assert(mono[0] == 1 && mono[1] == -2 && mono[2] == 32767);
    audio_mono_to_stereo(output, mono, 3);
    assert(output[0] == 1 && output[1] == 1 && output[2] == -2 && output[3] == -2);
    assert(output[4] == 32767 && output[5] == 32767);
    audio_ring ring;
    int16_t storage[4];
    int16_t in[] = {1, 2, 3, 4, 5, 6};
    assert(audio_ring_init(&ring, storage, 4));
    assert(audio_ring_write(&ring, in, 6) == 4);
    assert(audio_ring_count(&ring) == 4 && audio_ring_overflow(&ring) == 2);
    assert(audio_ring_read(&ring, mono, 2) == 2 && mono[0] == 1 && mono[1] == 2);
    assert(audio_ring_write(&ring, in + 4, 2) == 2);
    assert(audio_ring_read(&ring, mono, 4) == 4);
    assert(mono[0] == 3 && mono[1] == 4 && mono[2] == 5 && mono[3] == 6);
    assert(audio_ring_count(&ring) == 0);
    audio_playback p;
    audio_playback_init(&p, &ring, 4);
    assert(audio_ring_write(&ring, in, 3) == 3);
    memset(mono, 0x7f, sizeof mono);
    assert(audio_playback_render(&p, mono, 2) == 0 && mono[0] == 0 && mono[1] == 0);
    assert(audio_ring_write(&ring, in + 3, 1) == 1);
    assert(audio_playback_render(&p, mono, 3) == 3 && mono[0] == 1 && mono[2] == 3);
    assert(audio_playback_render(&p, mono, 3) == 1 && mono[0] == 4 && !mono[1] && !mono[2]);
    assert(audio_playback_underruns(&p) == 1);
    audio_playback_end(&p);
    assert(audio_playback_render(&p, mono, 2) == 0);
    assert(audio_playback_drained(&p) && !audio_playback_drained(&p));
    audio_playback_init(&p, &ring, 4);
    assert(audio_ring_write(&ring, in, 2) == 2);
    audio_playback_end(&p);
    assert(audio_playback_render(&p, mono, 3) == 2 && mono[0] == 1 && mono[1] == 2);
    assert(audio_playback_drained(&p) && !audio_playback_drained(&p));
    assert(audio_ring_init(&ring, long_storage, 4000));
    audio_playback_init(&p, &ring, 3200);
    assert(audio_ring_write(&ring, long_samples, 3199) == 3199);
    assert(audio_playback_render(&p, mono, 1) == 0);
    assert(audio_ring_write(&ring, long_samples, 1) == 1);
    assert(audio_playback_render(&p, mono, 1) == 1);
    assert(audio_ring_init(&ring, storage, 3));
    for (int i = 0; i < 20; i++) {
        assert(audio_ring_write(&ring, in, 3) == 3);
        assert(audio_ring_read(&ring, mono, 3) == 3);
        assert(!memcmp(mono, in, 3 * sizeof *in));
    }
    unsigned peak = 0, rms = 0;
    int16_t loud[] = {INT16_MAX, INT16_MIN};
    assert(audio_meter(loud, 2, &peak, &rms) == 100);
    assert(peak == 32768 && rms >= 32767);
    memset(mono, 0, sizeof mono);
    assert(audio_meter(mono, 4, &peak, &rms) == 0 && peak == 0 && rms == 0);
    int16_t quiet[] = {100, -100, 100, -100};
    unsigned quiet_level = audio_meter(quiet, 4, NULL, NULL);
    assert(quiet_level >= 27 && quiet_level <= 38);
    int16_t noise[] = {5, -5, 5, -5};
    assert(audio_meter(noise, 4, NULL, NULL) <= 2);
    assert(audio_normalize_gain(noise, 4) == 32768);
    assert(audio_normalize_gain(mono, 4) == 32768);
    int16_t voice[256];
    for (size_t i = 0; i < 256; i++) voice[i] = i % 2 ? 60 : -60;
    voice[0] = 1182;
    unsigned voice_level = audio_meter(voice, 256, &peak, &rms);
    assert(peak == 1182 && rms >= 90 && rms <= 100);
    assert(voice_level >= 27 && voice_level <= 38);
    uint32_t gain = audio_normalize_gain(voice, 256);
    assert(gain >= 19u * 32768u && gain < 20u * 32768u);
    int16_t room_noise[] = {30, -30, 30, -30};
    assert(audio_normalize_gain(room_noise, 4) == 32768);
    int16_t hiss[] = {150, -100, 50, -150, 100, -50, 150, -100};
    assert(audio_normalize_gain(hiss, 8) == 32768);
    int16_t tiny[256];
    for (size_t i = 0; i < 256; i++) tiny[i] = i % 2 ? 20 : -20;
    tiny[0] = 800;
    assert(audio_normalize_gain(tiny, 256) == 24u * 32768u);
    assert(audio_normalize_gain(loud, 2) < 32768);
    assert(audio_gain_volume(12345, 0) == 0);
    assert(audio_gain_volume(12345, 100) == 12345);
    assert(audio_gain_volume(12345, 50) > 0 && audio_gain_volume(12345, 50) < 12345);
    assert(audio_gain_q15(30000, 65536) == INT16_MAX);
    assert(audio_gain_q15(-30000, 65536) == INT16_MIN);
    test_concurrent();
    puts("audio buffers: PASS");
    return 0;
}
