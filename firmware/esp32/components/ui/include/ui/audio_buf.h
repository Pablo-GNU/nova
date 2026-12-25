#ifndef UI_AUDIO_BUF_H
#define UI_AUDIO_BUF_H
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>

/* One producer writes and one consumer reads; initialize only while quiescent. */
typedef struct {
    int16_t *storage;
    uint32_t capacity;
    _Atomic uint32_t read_index;
    _Atomic uint32_t write_index;
    _Atomic uint32_t overflow;
} audio_ring;

typedef struct {
    audio_ring *ring;
    size_t prebuffer;
    _Atomic int ended;
    int started;
    _Atomic int drained;
    int drained_reported;
    _Atomic uint32_t underruns;
} audio_playback;

void audio_stereo_to_mono(int16_t *out, const int16_t *in, size_t frames);
void audio_mono_to_stereo(int16_t *out, const int16_t *in, size_t frames);
int audio_ring_init(audio_ring *ring, int16_t *storage, size_t capacity);
size_t audio_ring_write(audio_ring *ring, const int16_t *samples, size_t count);
size_t audio_ring_read(audio_ring *ring, int16_t *samples, size_t count);
size_t audio_ring_count(const audio_ring *ring);
uint32_t audio_ring_overflow(const audio_ring *ring);
void audio_playback_init(audio_playback *playback, audio_ring *ring, size_t prebuffer);
/* The producer must publish all samples before ending the stream. */
void audio_playback_end(audio_playback *playback);
size_t audio_playback_render(audio_playback *playback, int16_t *out, size_t count);
/* Returns one once after the final sample is handed to the output consumer. */
int audio_playback_drained(audio_playback *playback);
uint32_t audio_playback_underruns(const audio_playback *playback);
unsigned audio_meter(const int16_t *samples, size_t count, unsigned *peak, unsigned *rms);
uint32_t audio_normalize_gain(const int16_t *samples, size_t count);
int16_t audio_gain_q15(int16_t sample, uint32_t gain);
int16_t audio_gain_volume(int16_t sample, unsigned volume);
#endif
