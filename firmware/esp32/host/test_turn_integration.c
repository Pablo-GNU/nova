#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "audio.h"
#include "nova_audio.h"
#include "nova_service_turn.h"
#include "turn_report.h"

static int16_t input[32000];
static size_t position;
static unsigned lines;
static bool refuse;
static char line[256];

void turn_report_emit(const char *text)
{
    lines++;
    snprintf(line, sizeof(line), "%s", text);
}

int64_t esp_timer_get_time(void)
{
    return 0;
}

int audio_is_ready(void)
{
    return 1;
}

int audio_capture_failed(void)
{
    return 0;
}

audio_stats audio_get_stats(void)
{
    return (audio_stats){0};
}

esp_err_t audio_capture_prelisten(void)
{
    position = 0;
    return ESP_OK;
}

size_t audio_capture_preroll(void)
{
    return 12800;
}

void audio_preroll_stats(unsigned *samples, unsigned *copy_us)
{
    *samples = 12800;
    *copy_us = 0;
}

esp_err_t audio_capture_start(void)
{
    return ESP_OK;
}

esp_err_t audio_capture_stop(void)
{
    return ESP_OK;
}

size_t audio_capture_read(int16_t *samples, size_t count, uint32_t timeout)
{
    (void)timeout;
    size_t available = sizeof(input) / sizeof(input[0]) - position;
    if (count > available)
    {
        count = available;
    }
    memcpy(samples, input + position, count * sizeof(*samples));
    position += count;
    return count;
}

esp_err_t audio_play_begin(void) { return ESP_OK; }
size_t audio_play_write(const int16_t *samples, size_t count)
{
    (void)samples;
    return count;
}
void audio_play_end(void) {}
audio_play_result audio_play_done(void) { return AUDIO_PLAY_FINISHED; }
esp_err_t audio_play_cancel(void) { return ESP_OK; }
uint32_t audio_play_played(void) { return 0; }

void power_board_raise(void) {}
bool nova_wake_accept(unsigned mean, bool checked)
{
    (void)mean;
    (void)checked;
    return true;
}

int nova_voice_start_wake(nova_voice *voice)
{
    (void)voice;
    if (refuse)
    {
        return 0;
    }
    nova_audio_mic(1, 6000, true);
    return 1;
}

int nova_voice_start(nova_voice *voice)
{
    (void)voice;
    return 0;
}

void nova_voice_press(nova_voice *voice) { (void)voice; }
const nova_voice_info *nova_voice_status(const nova_voice *voice)
{
    (void)voice;
    return NULL;
}

static void samples(void *ctx, const int16_t *data, size_t count)
{
    (void)ctx;
    (void)data;
    (void)count;
}

static void played(void *ctx, uint32_t stream, int ok)
{
    (void)ctx;
    (void)stream;
    (void)ok;
}

int main(void)
{
    assert(nova_audio_init(played, NULL) == ESP_OK);
    for (size_t i = 12800; i < sizeof(input) / sizeof(input[0]); i++)
    {
        int16_t amplitude = (i / 320) % 2 ? 600 : 1200;
        input[i] = (i & 1) ? amplitude : -amplitude;
    }
    nova_service_wake_result result = nova_service_turn_wake(NULL, 200, true);
    assert(result.started == 1 && result.wake);
    nova_audio_end end;
    while (position < sizeof(input) / sizeof(input[0]))
    {
        assert(nova_audio_step(samples, &end) == 0);
        assert(end == NOVA_AUDIO_END_NONE);
    }
    nova_endpoint_stats stats;
    nova_audio_report_stats(&stats);
    turn_report_end("none", &stats);
    assert(lines == 1);
    assert(strstr(line, "blocks=60 ") != NULL);
    assert(stats.loud > 0 && stats.started_ms >= 0 && stats.peak_rms == 1200);
    assert(strstr(line, "peak_rms=1200 ") != NULL);
    nova_audio_mic(0, 0, false);
    assert(nova_audio_step(samples, &end) == 0);
    refuse = true;
    result = nova_service_turn_wake(NULL, 200, true);
    assert(result.started == 0 && !turn_report_active() && lines == 1);
    return 0;
}
