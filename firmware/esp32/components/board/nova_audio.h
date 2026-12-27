#ifndef BOARD_NOVA_AUDIO_H
#define BOARD_NOVA_AUDIO_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "esp_err.h"
#include "nova/endpoint.h"

typedef enum {
    NOVA_AUDIO_END_NONE,
    NOVA_AUDIO_END_HEARD,
    NOVA_AUDIO_END_NOTHING,
    NOVA_AUDIO_END_FAILED
} nova_audio_end;

void nova_audio_report_begin(void);
void nova_audio_report_stats(nova_endpoint_stats *stats);
nova_endpoint_result nova_audio_report_result(void);

esp_err_t nova_audio_init(void (*played)(void *, uint32_t, int), void *ctx);
bool nova_audio_prelisten(bool wake_allowed);
void nova_audio_mic(int on, uint32_t no_speech_ms, bool wake);
int nova_audio_step(void (*samples)(void *, const int16_t *, size_t), nova_audio_end *end);
void nova_audio_play_start(void *ctx, uint32_t stream);
void nova_audio_play(void *ctx, const int16_t *samples, size_t count);
void nova_audio_play_end(void *ctx);
void nova_audio_play_stop(void *ctx);
void nova_audio_speech_progress(uint32_t *played, uint32_t *total);
void nova_audio_release(void);
int nova_audio_idle(void);

#endif
