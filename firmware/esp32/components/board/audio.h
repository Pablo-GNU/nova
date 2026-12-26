#ifndef BOARD_AUDIO_H
#define BOARD_AUDIO_H
#include <stddef.h>
#include <stdint.h>
#include "esp_err.h"

#define AUDIO_RATE 16000u
#define AUDIO_FRAME_SAMPLES 320u

typedef struct {
    uint32_t capture_overflow;
    uint32_t playback_overflow;
    uint32_t playback_underruns;
    uint32_t io_retries;
} audio_stats;

typedef enum {
    AUDIO_PLAY_PENDING,
    AUDIO_PLAY_FINISHED,
    AUDIO_PLAY_CANCELLED,
    AUDIO_PLAY_FAILED
} audio_play_result;

/* Register once before use; the tap and context must never be replaced. */
void audio_set_tap(void (*tap)(void *context, const int16_t *mono, size_t count),
                   void *context);
esp_err_t audio_init(void);
int audio_is_ready(void);
void audio_preroll_enable(int on);
size_t audio_capture_preroll(void);
void audio_preroll_stats(unsigned *samples, unsigned *copy_us);
esp_err_t audio_capture_start(void);
esp_err_t audio_capture_prelisten(void);
esp_err_t audio_capture_stop(void);
int audio_capture_failed(void);
size_t audio_capture_read(int16_t *samples, size_t count, uint32_t timeout_ms);
esp_err_t audio_play_begin(void);
size_t audio_play_write(const int16_t *samples, size_t count);
void audio_play_end(void);
esp_err_t audio_play_cancel(void);
audio_play_result audio_play_done(void);
uint32_t audio_play_played(void);
void audio_set_volume(unsigned volume);
unsigned audio_level(void);
audio_stats audio_get_stats(void);
#endif
