#include "nova_audio.h"

#include <stdlib.h>
#include <string.h>

#include "audio.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "nova/endpoint.h"
#include "prelisten.h"
#include "turn_report.h"
#include "ui/voice_play.h"

#define PLAY_SAMPLES 480000u
#define PSRAM (MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)

static voice_play playback;
static int16_t *play_storage;
static nova_endpoint_t *endpoint;
static bool report_endpoint_started;

void nova_audio_report_begin(void)
{
    report_endpoint_started = false;
}

void nova_audio_report_stats(nova_endpoint_stats *stats)
{
    *stats = (nova_endpoint_stats){ .started_ms = -1 };
    if (endpoint && report_endpoint_started)
    {
        nova_endpoint_get_stats(endpoint, stats);
    }
}
nova_endpoint_result nova_audio_report_result(void)
{
    return endpoint && report_endpoint_started ? endpoint->result : NOVA_ENDPOINT_CONTINUE;
}

static void (*played_callback)(void *, uint32_t, int);
static void *callback_ctx;
static int requested;
static int restart;
static uint32_t listen_no_speech_ms;
static int capturing;
static int stop_pending;
static int16_t block[AUDIO_FRAME_SAMPLES];
static size_t block_used;
static prelisten_state prelisten;
static size_t preroll_left;
static int wake_prelisten;
static int pending_nothing;
static uint32_t speech_received;
static uint32_t speech_stream;
static int speech_ended;
static int speech_begun;
static int speech_finished;

static uint64_t now_ms(void)
{
    return (uint64_t)esp_timer_get_time() / 1000;
}

static int capture_healthy(void)
{
    return capturing && audio_is_ready() && !audio_capture_failed() &&
        !audio_get_stats().capture_overflow;
}

static int driver_begin(void *ctx)
{
    (void)ctx;
    int result = audio_play_begin() == ESP_OK ? 0 : -1;
    if (!result && playback.count && playback.streams[0].id == speech_stream) {
        speech_begun = 1;
    }
    return result;
}

static size_t driver_write(void *ctx, const int16_t *samples, size_t count)
{
    (void)ctx;
    return audio_play_write(samples, count);
}

static void driver_end(void *ctx)
{
    (void)ctx;
    audio_play_end();
}

static voice_play_result driver_done(void *ctx)
{
    (void)ctx;
    switch (audio_play_done()) {
    case AUDIO_PLAY_PENDING:
        return VOICE_PLAY_PENDING;
    case AUDIO_PLAY_FINISHED:
        return VOICE_PLAY_FINISHED;
    case AUDIO_PLAY_CANCELLED:
        return VOICE_PLAY_CANCELLED;
    default:
        return VOICE_PLAY_FAILED;
    }
}

static int driver_cancel(void *ctx)
{
    (void)ctx;
    return audio_play_cancel() == ESP_OK ? 0 : -1;
}

static void driver_finished(void *ctx, uint32_t stream, int ok)
{
    (void)ctx;
    if (stream == speech_stream && ok) {
        speech_finished = 1;
    }
    played_callback(callback_ctx, stream, ok);
}

esp_err_t nova_audio_init(void (*played)(void *, uint32_t, int), void *ctx)
{
    if (!played || play_storage || endpoint) {
        return ESP_ERR_INVALID_STATE;
    }
    play_storage = heap_caps_malloc(PLAY_SAMPLES * sizeof(*play_storage), PSRAM);
    endpoint = heap_caps_malloc(sizeof(*endpoint), PSRAM);
    if (!play_storage || !endpoint) {
        free(play_storage);
        free(endpoint);
        play_storage = NULL;
        endpoint = NULL;
        return ESP_ERR_NO_MEM;
    }
    voice_play_driver driver = {
        driver_begin, driver_write, driver_end, driver_done, driver_cancel, driver_finished, NULL
    };
    if (!voice_play_init(&playback, play_storage, PLAY_SAMPLES, &driver)) {
        free(play_storage);
        free(endpoint);
        play_storage = NULL;
        endpoint = NULL;
        return ESP_ERR_INVALID_STATE;
    }
    played_callback = played;
    callback_ctx = ctx;
    return ESP_OK;
}

bool nova_audio_prelisten(bool wake_allowed)
{
    if (requested || capturing || stop_pending || !endpoint) {
        return false;
    }
    preroll_left = 0;
    wake_prelisten = 0;
    pending_nothing = 0;
    if (audio_capture_prelisten() == ESP_OK) {
        capturing = 1;
        preroll_left = audio_capture_preroll();
        wake_prelisten = wake_allowed && prelisten_wake_ready(preroll_left);
        (void)prelisten_event(&prelisten, PRELISTEN_WAKE, now_ms(), 1);
    }
    return wake_prelisten;
}

void nova_audio_mic(int on, uint32_t no_speech_ms, bool wake)
{
    prelisten_action action = prelisten_event(&prelisten,
        on ? PRELISTEN_ACCEPT : PRELISTEN_CANCEL, now_ms(), capture_healthy());
    if (on && wake) {
        if (!wake_prelisten) {
            action = PRELISTEN_END;
        } else {
            action = prelisten_resolve_adoption(action, 1);
        }
    } else if (on && wake_prelisten) {
        wake_prelisten = 0;
        action = PRELISTEN_RESTART;
    }
    requested = !!on;
    if (on) {
        listen_no_speech_ms = no_speech_ms;
    }
    if (on && action == PRELISTEN_ADOPT) {
        restart = 0;
        block_used = 0;
        nova_endpoint_start(endpoint, listen_no_speech_ms);
        report_endpoint_started = true;
    } else if (on) {
        preroll_left = 0;
        restart = action != PRELISTEN_END;
        if (action == PRELISTEN_END) {
            /* 4: prelisten expired or capture became unhealthy before adoption. */
            ESP_LOGW("wake", "wake: dropped reason=4 samples=%u healthy=%d",
                     (unsigned)audio_capture_preroll(), capture_healthy());
            requested = 0;
            pending_nothing = 1;
            wake_prelisten = 0;
        }
        if (capturing) {
            stop_pending = 1;
        }
    } else {
        preroll_left = 0;
        wake_prelisten = 0;
        pending_nothing = 0;
        restart = 0;
        if (capturing) {
            stop_pending = 1;
        }
    }
}

static void stop_capture(void)
{
    if (stop_pending && audio_capture_stop() == ESP_OK) {
        stop_pending = 0;
        capturing = 0;
        block_used = 0;
    }
}

int nova_audio_step(void (*samples)(void *, const int16_t *, size_t), nova_audio_end *end)
{
    if (!endpoint || !samples || !end) {
        return -1;
    }
    *end = NOVA_AUDIO_END_NONE;
    if (pending_nothing) {
        pending_nothing = 0;
        *end = NOVA_AUDIO_END_NOTHING;
    }
    if (prelisten_event(&prelisten, PRELISTEN_POLL, now_ms(), capture_healthy()) ==
        PRELISTEN_STOP) {
        preroll_left = 0;
        stop_pending = 1;
    }
    if (!requested && capturing && !prelisten.active) {
        stop_pending = 1;
    }
    stop_capture();
    if (requested && restart && !stop_pending) {
        restart = 0;
        block_used = 0;
        nova_endpoint_start(endpoint, listen_no_speech_ms);
        report_endpoint_started = true;
        stop_pending = 1;
        if (audio_capture_start() == ESP_OK) {
            capturing = 1;
            stop_pending = 0;
        } else {
            requested = 0;
            preroll_left = 0;
            wake_prelisten = 0;
            *end = NOVA_AUDIO_END_FAILED;
            stop_capture();
        }
    }
    if (capturing && requested && !stop_pending && audio_capture_failed()) {
        requested = 0;
        preroll_left = 0;
        wake_prelisten = 0;
        stop_pending = 1;
        *end = NOVA_AUDIO_END_FAILED;
    }
    unsigned frames = 0;
    while (capturing && requested && !stop_pending && frames < 8) {
        if (!wake_prelisten && preroll_left) {
            size_t skip = preroll_left < AUDIO_FRAME_SAMPLES ? preroll_left : AUDIO_FRAME_SAMPLES;
            size_t count = audio_capture_read(block, skip, 0);
            preroll_left -= count;
            frames++;
            if (count < skip) {
                break;
            }
            continue;
        }
        size_t count = audio_capture_read(block + block_used, AUDIO_FRAME_SAMPLES - block_used, 0);
        block_used += count;
        if (block_used != AUDIO_FRAME_SAMPLES) {
            break;
        }
        frames++;
        size_t pre = preroll_left < AUDIO_FRAME_SAMPLES ? preroll_left : AUDIO_FRAME_SAMPLES;
        if (pre)
        {
            turn_report_preroll(block, pre);
        }
        turn_report_sent(AUDIO_FRAME_SAMPLES);
        samples(callback_ctx, block, AUDIO_FRAME_SAMPLES);
        int live = prelisten_route_frame(&preroll_left, AUDIO_FRAME_SAMPLES);
        nova_endpoint_result result = live ? nova_endpoint_feed(endpoint, block,
            AUDIO_FRAME_SAMPLES) : NOVA_ENDPOINT_CONTINUE;
        block_used = 0;
        if (!requested) {
            preroll_left = 0;
            wake_prelisten = 0;
            stop_pending = 1;
            break;
        }
        if (result != NOVA_ENDPOINT_CONTINUE) {
            requested = 0;
            preroll_left = 0;
            wake_prelisten = 0;
            stop_pending = 1;
            *end = result == NOVA_ENDPOINT_HEARD ? NOVA_AUDIO_END_HEARD : NOVA_AUDIO_END_NOTHING;
            break;
        }
        if (audio_capture_failed()) {
            requested = 0;
            preroll_left = 0;
            wake_prelisten = 0;
            stop_pending = 1;
            *end = NOVA_AUDIO_END_FAILED;
            break;
        }
    }
    stop_capture();
    voice_play_pump(&playback);
    return 0;
}

void nova_audio_play_start(void *ctx, uint32_t stream)
{
    (void)ctx;
    speech_received = 0;
    speech_stream = stream;
    speech_ended = 0;
    speech_begun = 0;
    speech_finished = 0;
    voice_play_start(&playback, stream);
}

void nova_audio_play(void *ctx, const int16_t *samples, size_t count)
{
    (void)ctx;
    speech_received += (uint32_t)count;
    voice_play_write(&playback, samples, count);
}

void nova_audio_play_end(void *ctx)
{
    (void)ctx;
    speech_ended = 1;
    voice_play_end(&playback);
}

void nova_audio_speech_progress(uint32_t *played, uint32_t *total)
{
    uint32_t value = speech_finished ? speech_received :
        speech_begun ? audio_play_played() : 0;
    *played = value < speech_received ? value : speech_received;
    *total = speech_ended ? speech_received : 0;
}

void nova_audio_play_stop(void *ctx)
{
    (void)ctx;
    voice_play_stop(&playback);
}

void nova_audio_release(void)
{
    nova_audio_mic(0, 0, false);
    stop_capture();
    voice_play_stop(&playback);
}

int nova_audio_idle(void)
{
    return !capturing && !stop_pending && !requested && !playback.count && !playback.active &&
        !playback.cancelling && audio_play_done() != AUDIO_PLAY_PENDING;
}
