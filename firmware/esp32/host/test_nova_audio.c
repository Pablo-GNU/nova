#include <assert.h>
#include <stdlib.h>
#include <string.h>
#include "audio.h"
#include "nova_audio.h"
#include "nova/endpoint.h"

static int16_t input[32000];
static size_t available;
static size_t position;
static size_t preroll_count;
static int healthy = 1;
static int overflow;
static int starts;
static int prelisten_failure;
static int stops;
static int64_t clock_us;
static size_t sent;
static unsigned endpoint_frames;
static int16_t first_endpoint;
static size_t report_pre;
static size_t report_sent;

void turn_report_preroll(const int16_t *samples, size_t count)
{
    (void)samples;
    report_pre += count;
}

void turn_report_sent(size_t count)
{
    report_sent += count;
}

void nova_endpoint_get_stats(const nova_endpoint_t *endpoint, nova_endpoint_stats *stats)
{
    (void)endpoint;
    *stats = (nova_endpoint_stats){0};
}

int64_t esp_timer_get_time(void)
{
    return clock_us;
}

int audio_is_ready(void)
{
    return 1;
}

int audio_capture_failed(void)
{
    return !healthy;
}

audio_stats audio_get_stats(void)
{
    audio_stats stats = {0};
    stats.capture_overflow = (uint32_t)overflow;
    return stats;
}

esp_err_t audio_capture_prelisten(void)
{
    position = 0;
    return prelisten_failure ? ESP_ERR_INVALID_STATE : ESP_OK;
}

size_t audio_capture_preroll(void)
{
    return preroll_count;
}

esp_err_t audio_capture_start(void)
{
    starts++;
    position = available;
    return ESP_OK;
}

esp_err_t audio_capture_stop(void)
{
    stops++;
    return ESP_OK;
}

size_t audio_capture_read(int16_t *samples, size_t count, uint32_t timeout_ms)
{
    (void)timeout_ms;
    if (count > available - position) {
        count = available - position;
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

void nova_endpoint_start(nova_endpoint_t *endpoint, uint32_t no_speech_ms)
{
    (void)endpoint;
    (void)no_speech_ms;
    endpoint_frames = 0;
}

nova_endpoint_result nova_endpoint_feed(nova_endpoint_t *endpoint, const int16_t *samples,
                                        size_t count)
{
    (void)endpoint;
    assert(count == AUDIO_FRAME_SAMPLES);
    if (!endpoint_frames) {
        first_endpoint = samples[0];
    }
    endpoint_frames++;
    return NOVA_ENDPOINT_CONTINUE;
}

static void samples(void *ctx, const int16_t *data, size_t count)
{
    (void)ctx;
    assert(count == AUDIO_FRAME_SAMPLES);
    for (size_t i = 0; i < count; i++) {
        assert(data[i] == (int16_t)(sent + i));
    }
    sent += count;
}

static void played(void *ctx, uint32_t stream, int ok)
{
    (void)ctx;
    (void)stream;
    (void)ok;
}

static void setup(size_t before, size_t total)
{
    assert(total <= sizeof(input) / sizeof(input[0]));
    for (size_t i = 0; i < total; i++) {
        input[i] = (int16_t)i;
    }
    available = total;
    position = 0;
    preroll_count = before;
    sent = 0;
    report_pre = 0;
    report_sent = 0;
    healthy = 1;
    overflow = 0;
    prelisten_failure = 0;
}

static void stop(void)
{
    nova_audio_end end;
    nova_audio_mic(0, 0, false);
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE);
}

int main(void)
{
    assert(nova_audio_init(played, NULL) == ESP_OK);
    nova_audio_end end;
    setup(12801, 13760);
    assert(nova_audio_prelisten(true));
    nova_audio_mic(1, 6000, true);
    while (position < available) {
        size_t prior = sent;
        assert(nova_audio_step(samples, &end) == 0);
        assert(end == NOVA_AUDIO_END_NONE);
        assert(sent - prior <= 8 * AUDIO_FRAME_SAMPLES);
    }
    assert(sent == available);
    assert(report_pre == 12801 && report_sent == available);
    assert(endpoint_frames == 2 && first_endpoint == 13120);
    stop();

    setup(12799, 13119);
    assert(!nova_audio_prelisten(true));
    int cancelled_starts = starts;
    int cancelled_stops = stops;
    nova_audio_mic(0, 0, false);
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE && starts == cancelled_starts);
    assert(stops == cancelled_stops + 1 && sent == 0 && nova_audio_idle());

    setup(12799, 13119);
    assert(!nova_audio_prelisten(true));
    nova_audio_mic(1, 6000, false);
    sent = 12799;
    while (position < available) {
        assert(nova_audio_step(samples, &end) == 0);
        assert(end == NOVA_AUDIO_END_NONE);
    }
    assert(sent == 13119 && endpoint_frames == 1 && first_endpoint == 12799);
    stop();

    setup(12800, 13120);
    assert(!nova_audio_prelisten(false));
    nova_audio_mic(1, 6000, false);
    sent = 12800;
    while (position < available) {
        assert(nova_audio_step(samples, &end) == 0);
        assert(end == NOVA_AUDIO_END_NONE);
    }
    assert(sent == 13120 && endpoint_frames == 1 && first_endpoint == 12800);
    stop();

    setup(12800, 12800);
    assert(nova_audio_prelisten(true));
    clock_us += 1900000;
    assert(nova_audio_step(samples, &end) == 0);
    nova_audio_mic(1, 6000, false);
    int abandoned_starts = starts;
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE && starts == abandoned_starts + 1);
    available += AUDIO_FRAME_SAMPLES;
    for (size_t i = 12800; i < available; i++) {
        input[i] = (int16_t)i;
    }
    sent = 12800;
    assert(nova_audio_step(samples, &end) == 0);
    assert(sent == available);
    stop();

    setup(12800, 12800);
    assert(nova_audio_prelisten(true));
    nova_audio_mic(1, 6000, false);
    abandoned_starts = starts;
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE && starts == abandoned_starts + 1 && sent == 0);
    stop();

    setup(12800, 12800);
    assert(nova_audio_prelisten(true));
    clock_us += 1900000;
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE);
    nova_audio_mic(1, 6000, true);
    int old_starts = starts;
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NOTHING && starts == old_starts);
    stop();

    nova_audio_mic(1, 6000, true);
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NOTHING && starts == old_starts);
    stop();

    setup(12800, 12800);
    assert(nova_audio_prelisten(true));
    overflow = 1;
    nova_audio_mic(1, 6000, true);
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NOTHING && starts == old_starts);
    stop();

    setup(12800, 12800);
    assert(!nova_audio_prelisten(false));
    healthy = 0;
    nova_audio_mic(1, 6000, false);
    healthy = 1;
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE && starts == old_starts + 1);
    stop();

    setup(24000, 24000);
    prelisten_failure = 1;
    assert(!nova_audio_prelisten(true));
    nova_audio_mic(1, 6000, false);
    assert(nova_audio_step(samples, &end) == 0);
    assert(end == NOVA_AUDIO_END_NONE && starts == old_starts + 2);
    stop();
    assert(stops >= 4);
    return 0;
}
