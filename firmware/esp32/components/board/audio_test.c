#include "audio_test.h"
#include <stdatomic.h>
#include <stdlib.h>
#include "audio.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "ui/audio_buf.h"

#define TEST_SAMPLES (3u * AUDIO_RATE)

static _Atomic int state;
static _Atomic int cancelled;

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static int capture(int16_t *samples, size_t *count)
{
    if (audio_capture_start() != ESP_OK) return 0;
    int64_t deadline = esp_timer_get_time() + 6000000;
    while (*count < TEST_SAMPLES && !atomic_load(&cancelled) && audio_is_ready() &&
           esp_timer_get_time() < deadline) {
        size_t remain = TEST_SAMPLES - *count;
        size_t frames = remain < AUDIO_FRAME_SAMPLES ? remain : AUDIO_FRAME_SAMPLES;
        *count += audio_capture_read(samples + *count, frames, 50);
    }
    esp_err_t error = audio_capture_stop();
    return error == ESP_OK && !audio_capture_failed() &&
           (*count == TEST_SAMPLES || atomic_load(&cancelled));
}

static int play(const int16_t *samples, size_t count)
{
    if (audio_play_begin() != ESP_OK) return 0;
    size_t written = 0;
    int64_t deadline = esp_timer_get_time() + 10000000;
    while (written < count && !atomic_load(&cancelled) && audio_is_ready() &&
           esp_timer_get_time() < deadline) {
        written += audio_play_write(samples + written, count - written);
        if (written < count) vTaskDelay(pdMS_TO_TICKS(10));
    }
    if (atomic_load(&cancelled)) return audio_play_cancel() == ESP_OK;
    if (written != count) {
        (void)audio_play_cancel();
        return 0;
    }
    audio_play_end();
    while (!atomic_load(&cancelled) && audio_is_ready() && esp_timer_get_time() < deadline) {
        audio_play_result result = audio_play_done();
        if (result == AUDIO_PLAY_FINISHED) return 1;
        if (result == AUDIO_PLAY_CANCELLED || result == AUDIO_PLAY_FAILED) return 0;
        vTaskDelay(pdMS_TO_TICKS(10));
    }
    if (atomic_load(&cancelled)) return audio_play_cancel() == ESP_OK;
    (void)audio_play_cancel();
    return 0;
}

static void test_task(void *arg)
{
    (void)arg;
    int16_t *samples = heap_caps_malloc(TEST_SAMPLES * sizeof *samples,
                                        MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    size_t count = 0;
    int ok = samples && capture(samples, &count);
    unsigned peak = 0;
    unsigned rms = 0;
    uint32_t gain = 32768;
    if (samples && count) (void)audio_meter(samples, count, &peak, &rms);
    if (ok && !atomic_load(&cancelled)) {
        gain = audio_normalize_gain(samples, count);
        for (size_t i = 0; i < count; i++) samples[i] = audio_gain_q15(samples[i], gain);
        atomic_store(&state, AUDIO_TEST_SPEAKING);
        ok = play(samples, count);
    }
    audio_stats stats = audio_get_stats();
    ESP_LOGI("audio-test", "peak=%u rms=%u gain=%u.%02ux capture_overflow=%u "
             "playback_overflow=%u underrun=%u io_retries=%u", peak, rms,
             (unsigned)(gain / 32768u), (unsigned)(gain * 100u / 32768u % 100u),
             (unsigned)stats.capture_overflow, (unsigned)stats.playback_overflow,
             (unsigned)stats.playback_underruns, (unsigned)stats.io_retries);
    if (samples) {
        clear(samples, TEST_SAMPLES * sizeof *samples);
        free(samples);
    }
    atomic_store(&state, ok || atomic_load(&cancelled) ? AUDIO_TEST_IDLE : AUDIO_TEST_ERROR);
    vTaskDelete(NULL);
}

int audio_test_start(void)
{
    int expected = AUDIO_TEST_IDLE;
    if (!atomic_compare_exchange_strong(&state, &expected, AUDIO_TEST_LISTENING)) return 0;
    atomic_store(&cancelled, 0);
    if (!audio_is_ready() || xTaskCreate(test_task, "audio-test", 4096, NULL, 5, NULL) != pdPASS) {
        atomic_store(&state, AUDIO_TEST_ERROR);
        return 0;
    }
    return 1;
}

void audio_test_cancel(void)
{
    atomic_store(&cancelled, 1);
}

audio_test_state audio_test_status(void)
{
    return (audio_test_state)atomic_load(&state);
}

void audio_test_clear_error(void)
{
    int expected = AUDIO_TEST_ERROR;
    (void)atomic_compare_exchange_strong(&state, &expected, AUDIO_TEST_IDLE);
}
