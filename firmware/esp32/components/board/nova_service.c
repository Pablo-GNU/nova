#include "nova_service.h"
#include "nova_service_power.h"
#include "nova_service_turn.h"
#include "power_board.h"
#include "nova_service_wants.h"
#include "nova_quiet_sync.h"

#include <stdatomic.h>
#include "esp_attr.h"
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "audio.h"
#include "prelisten.h"
#include "clock.h"
#include "crypto_lock.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "mic_level.h"
#include "nova_audio.h"
#include "nova_net.h"
#include "renewal.h"
#include "trust_service.h"
#include "speech_total.h"
#include "store.h"
#include "wake_service.h"
#include "turn_report.h"

static nova_link *link;
static nova_voice *voice;
static SemaphoreHandle_t snapshot_lock;
static EXT_RAM_BSS_ATTR nova_service_info snapshot;
static EXT_RAM_BSS_ATTR nova_service_info published;
static TaskHandle_t task;
static atomic_uint mic_level;
static atomic_int style_pending;
static atomic_int style_connected;
static atomic_int style_failed;
static int style_known;
static int style_gentleman;
static EXT_RAM_BSS_ATTR nova_msg_t style_message;
static EXT_RAM_BSS_ATTR nova_quiet_config quiet;
static EXT_RAM_BSS_ATTR nova_quiet_config quiet_next;
static uint64_t quiet_stored_revision;
static int quiet_stored;
static nova_quiet_sync quiet_sync;
static int quiet_value;
static atomic_int quiet_pending;
static atomic_int quiet_connected;
static atomic_int quiet_failed;
static atomic_int network_up;
static atomic_uint network_generation;
static atomic_int mute_requested;
/* Zero means no request; otherwise the stored value is the detection mean plus one. */
static atomic_uint wake_requested;
static atomic_bool identity_bound;
static atomic_int pause_requested;
static atomic_int pause_acknowledged;
static atomic_uint bound_version;
static portMUX_TYPE press_lock = portMUX_INITIALIZER_UNLOCKED;
static uint64_t press_time;
static int press_pending;
static int press_allowed;
static char node_id[NOVA_ID_SIZE];
static EXT_RAM_BSS_ATTR char last_transcript[NOVA_TEXT_SIZE];
static EXT_RAM_BSS_ATTR char last_reply[NOVA_TEXT_SIZE];
static int (*load_credentials)(void *, nova_link_credentials *);
static void (*release_credentials)(void *, nova_link_credentials *);
static int suppress_audio;
static int pause_delivery;
static speech_total_state speech_state;
static uint32_t speech_stream;
static uint32_t speech_stream_reply;
static int speech_stream_valid;

static uint64_t ticks_ms(void *ctx)
{
    (void)ctx;
    return (uint64_t)esp_timer_get_time() / 1000;
}

static uint64_t wall_ms(void *ctx)
{
    (void)ctx;
    int64_t seconds = (int64_t)time(NULL);
    return seconds > 0 ? (uint64_t)seconds * 1000 : 0;
}

static int random_bytes(void *ctx, uint8_t *data, size_t length)
{
    (void)ctx;
    esp_fill_random(data, length);
    return 0;
}

static int credentials(void *ctx, nova_link_credentials *out)
{
    if (load_credentials(ctx, out)) {
        return -1;
    }
    size_t length = strlen(out->node_id);
    if (length >= sizeof(node_id)) {
        release_credentials(ctx, out);
        return -1;
    }
    memcpy(node_id, out->node_id, length + 1);
    return 0;
}

static int voice_send(void *ctx, int type, const uint8_t *data, size_t length)
{
    (void)ctx;
    return nova_link_send(link, (nova_ws_type)type, data, length);
}

static void voice_mic(void *ctx, int on)
{
    (void)ctx;
    if (!suppress_audio) {
        uint32_t no_speech_ms = nova_voice_status(voice)->follow_up ? 3000u : 6000u;
        nova_audio_mic(on && !atomic_load(&mute_requested), no_speech_ms,
                       nova_voice_wake_turn(voice));
    }
}

static void voice_play_start(void *ctx, uint32_t stream)
{
    if (!suppress_audio) {
        uint32_t played;
        uint32_t total;
        uint64_t out_played;
        uint64_t out_total;
        if (speech_stream_valid) {
            nova_audio_speech_progress(&played, &total);
            speech_total_update(&speech_state, speech_stream_reply, speech_stream, played, total,
                                &out_played, &out_total);
        }
        speech_stream = stream;
        speech_stream_reply = nova_voice_status(voice)->reply_serial;
        speech_stream_valid = 1;
        nova_audio_play_start(ctx, stream);
    }
}

static void voice_play_data(void *ctx, const int16_t *samples, size_t count)
{
    if (!suppress_audio) {
        nova_audio_play(ctx, samples, count);
    }
}

static void voice_play_end(void *ctx)
{
    if (!suppress_audio) {
        nova_audio_play_end(ctx);
    }
}

static void voice_play_stop(void *ctx)
{
    if (!suppress_audio) {
        nova_audio_play_stop(ctx);
    }
}

/* The nova-service task owns reports, including audio pumping and voice callbacks. */
static void voice_changed(void *ctx)
{
    (void)ctx;
    const nova_voice_info *info = nova_voice_status(voice);
    if (!info)
    {
        return;
    }
    static nova_voice_state previous = NOVA_VOICE_OFFLINE;
    nova_voice_state before = previous;
    previous = info->state;
    if (info->state == NOVA_VOICE_LISTENING && before != NOVA_VOICE_LISTENING &&
        (!nova_service_turn_starting() || before == NOVA_VOICE_THINKING ||
         before == NOVA_VOICE_SPEAKING))
    {
        if (turn_report_active())
        {
            nova_endpoint_stats stats;
            nova_audio_report_stats(&stats);
            turn_report_end("replaced", &stats);
        }
        turn_report_begin(0, 0, 0);
        nova_audio_report_begin();
    }
    else if ((info->state == NOVA_VOICE_IDLE || info->state == NOVA_VOICE_OFFLINE) &&
             turn_report_active())
    {
        static const char *const names[] = {
            "none", "rejected", "nothing_heard", "timeout", "core_error",
            "connection_lost", "playback"
        };
        unsigned reason = (unsigned)info->reason;
        const char *end = reason < sizeof(names) / sizeof(names[0]) ? names[reason] : "none";
        nova_endpoint_result endpoint_result = nova_audio_report_result();
        if (endpoint_result == NOVA_ENDPOINT_HEARD)
        {
            end = "heard";
        }
        else if (endpoint_result == NOVA_ENDPOINT_NOTHING)
        {
            end = "nothing_heard";
        }
        else if (info->recording_limit_reached)
        {
            end = "limit";
        }
        nova_endpoint_stats stats;
        nova_audio_report_stats(&stats);
        turn_report_end(end, &stats);
    }
}

void turn_report_emit(const char *line)
{
    ESP_LOGI("nova-service", "%s", line);
}

static void played(void *ctx, uint32_t stream, int ok)
{
    (void)ctx;
    nova_voice_played(voice, stream, ok);
}

static void samples(void *ctx, const int16_t *data, size_t count)
{
    (void)ctx;
    unsigned previous = atomic_load(&mic_level);
    atomic_store(&mic_level, mic_level_update(data, count, previous));
    nova_voice_mic(voice, data, count);
}

static void recalculate_quiet(int ready)
{
    time_t current = time(NULL);
    struct tm local;
    int clock_valid = board_clock_valid() && board_clock_local(current, &local);
    int local_value = quiet.manual_on;
    if (clock_valid) {
        int weekday = local.tm_wday == 0 ? 7 : local.tm_wday;
        int minute = local.tm_hour * 60 + local.tm_min;
        local_value = nova_quiet_now(&quiet, 0, weekday, minute, (uint64_t)current * 1000);
    }
    quiet_value = nova_quiet_sync_value(ready, quiet_sync.snapshot, clock_valid,
                                        quiet.state_active, local_value);
}

static void message(void *ctx, nova_ws_type type, const uint8_t *data, size_t length)
{
    (void)ctx;
    power_board_raise();
    if (renewal_message(type, data, length) || trust_message(type, data, length)) {
        return;
    }
    if (type == NOVA_WS_TEXT && length <= 262144 && nova_service_wants(data, length) &&
        nova_parse((const char *)data, length, &style_message) == 0) {
        if (style_message.kind == NOVA_MSG_STYLE_RESULT ||
            style_message.kind == NOVA_MSG_STYLE_CHANGED) {
            if (style_message.data.style.avatar != NOVA_STYLE_UNKNOWN) {
                style_gentleman = style_message.data.style.avatar == NOVA_STYLE_GENTLEMAN;
                style_known = 1;
            }
            return;
        }
        if (style_message.kind == NOVA_MSG_QUIET_RESULT ||
            style_message.kind == NOVA_MSG_QUIET_CHANGED) {
            if (style_message.kind == NOVA_MSG_QUIET_RESULT &&
                nova_quiet_sync_result(&quiet_sync,
                    style_message.has_ref ? style_message.ref : NULL,
                    style_message.data.quiet.ok)) {
                atomic_store(&quiet_failed, 1);
            }
            if (style_message.data.quiet.has_snapshot) {
                if (nova_quiet_from_message(&quiet_next, (const char *)data, length, node_id)) {
                    ESP_LOGW("nova-service", "invalid quiet snapshot");
                    nova_quiet_sync_snapshot(&quiet_sync, 0);
                } else {
                    quiet = quiet_next;
                    nova_quiet_sync_snapshot(&quiet_sync, 1);
                    atomic_store(&quiet_failed, 0);
                    char rule[NOVA_ZONE_RULE_MAX + 1];
                    int zone = nova_zone_from_message(rule, (const char *)data, length);
                    if (zone == 1) {
                        board_clock_set_zone(rule);
                        recalculate_quiet(atomic_load(&quiet_connected));
                    } else if (zone < 0) {
                        ESP_LOGW("nova-service", "invalid time zone in quiet snapshot");
                    }
                    if ((!quiet_stored || quiet.revision != quiet_stored_revision) &&
                        store_save_quiet(&quiet)) {
                        quiet_stored = 1;
                        quiet_stored_revision = quiet.revision;
                    }
                }
            }
            return;
        }
    }
    if (suppress_audio && !pause_delivery) {
        return;
    }
    nova_voice_message(voice, type, data, length);
    const nova_voice_info *info = nova_voice_status(voice);
    if (strcmp(last_transcript, info->transcript)) {
        nova_link_reply_ok(link);
        memcpy(last_transcript, info->transcript, sizeof(last_transcript));
    }
    if (strcmp(last_reply, info->reply)) {
        nova_link_reply_ok(link);
        memcpy(last_reply, info->reply, sizeof(last_reply));
    }
}

static void copy_text(char *dst, size_t capacity, const char *src)
{
    size_t length = strlen(src);
    if (length >= capacity) {
        length = capacity - 1;
        while (length && ((unsigned char)src[length] & 0xc0) == 0x80) {
            length--;
        }
    }
    memcpy(dst, src, length);
    dst[length] = 0;
}

static void publish(nova_link_state state, nova_link_reason reason)
{
    const nova_voice_info *info = nova_voice_status(voice);
    nova_service_info next = {0};
    next.link_state = state;
    next.link_reason = reason;
    next.voice_state = info->state;
    next.voice_reason = info->reason;
    next.muted = info->muted;
    next.follow_up = info->follow_up;
    next.notice = info->notice;
    next.gentleman = style_gentleman;
    next.style_known = style_known;
    next.style_failed = atomic_load(&style_failed);
    next.quiet = quiet_value;
    next.quiet_supported = atomic_load(&quiet_connected);
    next.quiet_failed = atomic_load(&quiet_failed);
    copy_text(next.transcript, sizeof(next.transcript), info->transcript);
    copy_text(next.reply, sizeof(next.reply), info->reply);
    uint32_t played = 0;
    uint32_t total = 0;
    next.speech_reply = info->reply_serial;
    if (speech_stream_valid && info->state == NOVA_VOICE_SPEAKING) {
        speech_stream_reply = info->reply_serial;
    }
    if (speech_stream_valid && speech_stream_reply == info->reply_serial) {
        nova_audio_speech_progress(&played, &total);
    }
    speech_total_update(&speech_state, info->reply_serial,
                        speech_stream_valid ? speech_stream : 0, played, total,
                        &next.speech_played, &next.speech_total);
    int link_changed = published.link_state != next.link_state ||
        published.link_reason != next.link_reason;
    int voice_changed_state = published.voice_state != next.voice_state ||
        published.voice_reason != next.voice_reason || published.muted != next.muted ||
        published.follow_up != next.follow_up || published.notice != next.notice;
    int changed = link_changed || voice_changed_state ||
        published.gentleman != next.gentleman || published.style_known != next.style_known ||
        published.style_failed != next.style_failed || published.quiet != next.quiet ||
        published.quiet_supported != next.quiet_supported ||
        published.quiet_failed != next.quiet_failed ||
        strcmp(published.transcript, next.transcript) || strcmp(published.reply, next.reply);
    next.change = published.change + (changed ? 1 : 0);
    if (published.quiet != next.quiet) {
        ESP_LOGI("nova-service", "quiet=%d", next.quiet);
    }
    published = next;
    xSemaphoreTake(snapshot_lock, portMAX_DELAY);
    snapshot = next;
    xSemaphoreGive(snapshot_lock);
    if (link_changed) {
        ESP_LOGI("nova-service", "link state=%d reason=%d", (int)state, (int)reason);
    }
    if (voice_changed_state) {
        ESP_LOGI("nova-service", "voice state=%d reason=%d", (int)info->state,
                 (int)info->reason);
    }
}

static int send_style(int set, int gentleman)
{
    nova_env_t env = {0};
    env.now_ms = wall_ms(NULL);
    env.node = node_id;
    if (random_bytes(NULL, env.random, sizeof env.random)) {
        return -1;
    }
    char buffer[512];
    int length = set ? nova_build_style_set(buffer, sizeof buffer, &env,
        gentleman ? NOVA_STYLE_GENTLEMAN : NOVA_STYLE_PABLO) :
        nova_build_style_get(buffer, sizeof buffer, &env);
    if (length < 0) {
        return -1;
    }
    return nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)buffer, (size_t)length);
}

static int send_quiet(int set, int on)
{
    nova_env_t env = {0};
    env.now_ms = wall_ms(NULL);
    env.node = node_id;
    if (random_bytes(NULL, env.random, sizeof(env.random))) {
        return -1;
    }
    char buffer[512];
    int length = set ? nova_build_quiet_set(buffer, sizeof(buffer), &env, on != 0) :
        nova_build_quiet_get(buffer, sizeof(buffer), &env);
    if (length < 0) {
        return -1;
    }
    if (set) {
        char id[27];
        if (nova_ulid(id, env.now_ms, env.random)) {
            return -1;
        }
        nova_quiet_sync_change(&quiet_sync, id);
    }
    return nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)buffer, (size_t)length);
}

static void service_task(void *arg)
{
    (void)arg;
    uint32_t start = 0;
    xTaskNotifyWait(0, UINT32_MAX, &start, portMAX_DELAY);
    if (start != 1) {
        vTaskDeleteWithCaps(NULL);
        return;
    }
    quiet_stored = store_load_quiet(&quiet);
    quiet_stored_revision = quiet.revision;
    uint64_t last_quiet = 0;
    int quiet_evaluated = 0;
    int connected = 0;
    int voice_online = 0;
    int pausing = 0;
    uint64_t pause_started = 0;
    unsigned seen_bound = 0;
    unsigned seen_network = 0;
    int switch_ready = 0;
    uint64_t last_heap = ticks_ms(NULL);
    uint32_t playback_ended_ms = (uint32_t)last_heap;
    int was_playing = 0;
    int wake_attempted = 0;
    for (;;) {
        if (!wake_attempted && atomic_load(&identity_bound)) {
            wake_attempted = 1;
            (void)nova_wake_service_start();
        }
        crypto_lock();
        int muted = atomic_load(&mute_requested);
        nova_voice_mute(voice, muted);
        if (muted) {
            nova_audio_mic(0, 0, false);
        }
        int up = atomic_load(&network_up);
        unsigned generation = atomic_load(&network_generation);
        if (generation != seen_network) {
            seen_network = generation;
            switch_ready = 0;
            nova_net_new_network();
        }
        int pause = atomic_load(&pause_requested);
        unsigned bound = atomic_load(&bound_version);
        uint64_t pressed = 0;
        portENTER_CRITICAL(&press_lock);
        if (press_pending) {
            pressed = press_time;
            press_pending = 0;
        }
        portEXIT_CRITICAL(&press_lock);
        if (bound != seen_bound) {
            seen_bound = bound;
            nova_net_reset_renewer();
            nova_link_retry(link);
        }
        nova_link_set_network(link, up);
        if (pause && !pausing) {
            nova_audio_release();
            suppress_audio = 1;
            pausing = 1;
            if (voice_online && nova_voice_status(voice)->state == NOVA_VOICE_LISTENING) {
                pause_delivery = 1;
                pause_started = ticks_ms(NULL);
                nova_voice_press(voice);
                nova_voice_tick(voice);
            } else if (voice_online) {
                nova_voice_connected(voice, 0);
                voice_online = 0;
            }
        } else if (!pause && pausing) {
            atomic_store(&pause_acknowledged, 0);
            pause_delivery = 0;
            suppress_audio = 0;
            pausing = 0;
        }
        int connected_before_step = nova_link_status(link, NULL, NULL, NULL) ==
            NOVA_LINK_CONNECTED;
        if (!connected_before_step) {
            portENTER_CRITICAL(&press_lock);
            press_allowed = 0;
            portEXIT_CRITICAL(&press_lock);
        }
        nova_voice_state state = nova_voice_status(voice)->state;
        uint32_t max_ms = state == NOVA_VOICE_LISTENING || state == NOVA_VOICE_SPEAKING ?
            10 : 20;
        if (!connected_before_step) {
            power_board_raise();
        }
        (void)nova_link_step(link, max_ms);
        nova_link_reason reason;
        nova_link_state link_state = nova_link_status(link, &reason, NULL, NULL);
        int now_connected = link_state == NOVA_LINK_CONNECTED;
        int style_ready = now_connected && nova_link_accepted_minor(link) >= 14;
        int quiet_ready = now_connected && nova_link_accepted_minor(link) >= 15;
        atomic_store(&style_connected, style_ready);
        atomic_store(&quiet_connected, quiet_ready);
        if (now_connected && !connected) {
            nova_net_connected();
            if (style_ready) {
                (void)send_style(0, 0);
            }
            atomic_store(&quiet_failed, 0);
        }
        if (!now_connected) {
            nova_quiet_sync_reset(&quiet_sync);
        }
        if (nova_quiet_sync_request(&quiet_sync, quiet_ready, ticks_ms(NULL))) {
            (void)send_quiet(0, 0);
        }
        connected = now_connected;
        int requested_style = atomic_exchange(&style_pending, 0);
        if (requested_style && (!style_ready || send_style(1, requested_style == 2))) {
            atomic_store(&style_failed, 1);
        }
        int requested_quiet = atomic_exchange(&quiet_pending, 0);
        if (requested_quiet && (!quiet_ready || send_quiet(1, requested_quiet == 2))) {
            atomic_store(&quiet_failed, 1);
        }
        uint64_t quiet_tick = ticks_ms(NULL);
        if (!quiet_evaluated || quiet_tick - last_quiet >= 1000) {
            quiet_evaluated = 1;
            last_quiet = quiet_tick;
            recalculate_quiet(quiet_ready);
        }
        crypto_session_set(connected);
        if (pause_delivery && (!connected || ticks_ms(NULL) - pause_started >= 1000)) {
            pause_delivery = 0;
        }
        int want_voice = connected && (!pausing || pause_delivery);
        if (want_voice != voice_online) {
            nova_voice_connected(voice, want_voice);
            voice_online = want_voice;
        }
        portENTER_CRITICAL(&press_lock);
        press_allowed = connected && !pausing && atomic_load(&network_up) &&
            !atomic_load(&pause_requested) &&
            (!atomic_load(&mute_requested) || nova_voice_status(voice)->state != NOVA_VOICE_IDLE);
        portEXIT_CRITICAL(&press_lock);
        if (pressed && connected_before_step && connected && !pausing &&
            atomic_load(&network_up) &&
            !atomic_load(&pause_requested) &&
            (!atomic_load(&mute_requested) || nova_voice_status(voice)->state != NOVA_VOICE_IDLE) &&
            ticks_ms(NULL) - pressed <= 1000) {
            nova_service_turn_press(voice);
        }
        unsigned wake_request = atomic_exchange(&wake_requested, 0);
        if (wake_request && connected_before_step && connected &&
            !pausing && atomic_load(&network_up) && !atomic_load(&pause_requested) &&
            !atomic_load(&mute_requested) &&
            nova_voice_status(voice)->state == NOVA_VOICE_IDLE &&
            !nova_voice_follow_waiting(voice) && nova_audio_idle()) {
            nova_service_wake_result result = nova_service_turn_wake(
                voice, wake_request - 1, nova_link_accepted_minor(link) >= 16);
            ESP_LOGI("wake", "wake: preroll samples=%u copy_us=%u wake=%d",
                     result.preroll_samples, result.copy_us, result.wake && result.started == 1);
            if (!prelisten_copy_ok(result.preroll_samples, result.copy_us)) {
                ESP_LOGW("wake", "wake: copy too slow samples=%u copy_us=%u limit_us=%u",
                         result.preroll_samples, result.copy_us, AUDIO_DMA_SAFE_US);
            }
            if (result.drop_reason) {
                ESP_LOGW("wake", "wake: dropped reason=%d mean=%u samples=%u copy_us=%u",
                         result.drop_reason, wake_request - 1, result.preroll_samples, result.copy_us);
            }
        } else if (wake_request) {
            /* 3: service unavailable or voice busy. */
            ESP_LOGW("wake", "wake: dropped reason=3 mean=%u", wake_request - 1);
        }
        if (!atomic_load(&pause_acknowledged)) {
            nova_audio_end end;
            (void)nova_audio_step(samples, &end);
            if (!pausing && end != NOVA_AUDIO_END_NONE) {
                nova_voice_end(voice, end == NOVA_AUDIO_END_HEARD);
            }
            if (pausing && !pause_delivery && nova_audio_idle()) {
                suppress_audio = 1;
                atomic_store(&pause_acknowledged, 1);
            }
        }
        nova_voice_tick(voice);
        if (!atomic_load(&pause_acknowledged) &&
            nova_voice_status(voice)->state != NOVA_VOICE_LISTENING) {
            nova_audio_mic(0, 0, false);
            nova_audio_end ignored;
            (void)nova_audio_step(samples, &ignored);
        }
        link_state = nova_link_status(link, &reason, NULL, NULL);
        const nova_voice_info *wake_info = nova_voice_status(voice);
        int playing = wake_info->state == NOVA_VOICE_SPEAKING || !nova_audio_idle();
        if (was_playing && !playing) {
            playback_ended_ms = (uint32_t)ticks_ms(NULL);
        }
        was_playing = playing;
        nova_wake_facts wake_facts = {
            .idle = wake_info->state == NOVA_VOICE_IDLE,
            .connected = link_state == NOVA_LINK_CONNECTED && atomic_load(&network_up),
            .muted = atomic_load(&mute_requested),
            .paused = pausing || atomic_load(&pause_requested),
            .playing = playing,
            .follow_up = wake_info->follow_up || nova_voice_follow_waiting(voice),
            .playback_ended_ms = playback_ended_ms
        };
        nova_wake_service_facts(&wake_facts);
        crypto_session_set(link_state == NOVA_LINK_CONNECTED);
        portENTER_CRITICAL(&press_lock);
        int pending_press = press_pending;
        portEXIT_CRITICAL(&press_lock);
        int quiet = nova_voice_status(voice)->state == NOVA_VOICE_IDLE && !pausing &&
            !atomic_load(&pause_requested) && !pending_press && !pressed;
        if (link_state != NOVA_LINK_CONNECTED) switch_ready = 0;
        int probe_allowed = quiet && link_state == NOVA_LINK_CONNECTED && up &&
            atomic_load(&network_up) && !atomic_load(&wake_requested) &&
            !nova_voice_follow_waiting(voice) && !wake_info->follow_up && nova_audio_idle();
        if (!switch_ready) switch_ready = nova_net_probe_step(probe_allowed);
        else if (!probe_allowed) (void)nova_net_probe_step(0);
        if (switch_ready && probe_allowed) {
            portENTER_CRITICAL(&press_lock);
            int can_switch = !press_pending && !atomic_load(&wake_requested) &&
                atomic_load(&network_up) && !atomic_load(&pause_requested);
            if (can_switch) press_allowed = 0;
            portEXIT_CRITICAL(&press_lock);
            if (can_switch) {
                switch_ready = 0;
                nova_link_set_network(link, 0);
                (void)nova_link_step(link, 0);
                link_state = nova_link_status(link, &reason, NULL, NULL);
                connected = 0;
            }
        }
        renewal_step(link, link_state, reason, quiet);
        if (trust_pending()) {
            power_board_raise();
        }
        trust_step(link, link_state, quiet);
        power_inputs_t power = {
            .voice = nova_service_power_voice(wake_info->state),
            .link = link_state == NOVA_LINK_CONNECTED ? POWER_LINK_CONNECTED :
                link_state == NOVA_LINK_CONNECTING ? POWER_LINK_CONNECTING : POWER_LINK_DOWN,
            .wake = atomic_load(&wake_requested) != 0,
            .trust_work = false
        };
        power_board_tick(&power);
        publish(link_state, reason);
        uint64_t now = ticks_ms(NULL);
        if (now - last_heap >= 60000) {
            last_heap = now;
            ESP_LOGI("nova-service", "stack=%u internal=%u psram=%u",
                     (unsigned)uxTaskGetStackHighWaterMark(NULL),
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT));
        }
        crypto_unlock();
        vTaskDelay(1);
    }
}

esp_err_t nova_service_init(void)
{
    if (task || snapshot_lock) {
        return ESP_ERR_INVALID_STATE;
    }
    snapshot_lock = xSemaphoreCreateMutex();
    if (!snapshot_lock) {
        return ESP_ERR_NO_MEM;
    }
    snapshot.link_state = NOVA_LINK_NETWORK_DOWN;
    snapshot.voice_state = NOVA_VOICE_OFFLINE;
    published = snapshot;
    nova_link_config config = {0};
    nova_net_fill(&config);
    load_credentials = config.credentials;
    release_credentials = config.release;
    config.credentials = credentials;
    config.message = message;
    link = nova_link_new(&config);
    nova_voice_config voice_config = {
        voice_send, voice_mic, voice_play_start, voice_play_data, voice_play_end,
        voice_play_stop, voice_changed, wall_ms, ticks_ms, random_bytes, NULL, node_id
    };
    voice = nova_voice_new(&voice_config);
    if (!link || !voice) {
        goto fail;
    }
    nova_voice_follow_up(voice, 1);
    if (xTaskCreateWithCaps(service_task, "nova-service", 16384, NULL, 5, &task,
                            MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT) != pdPASS) {
        task = NULL;
        goto fail;
    }
    esp_err_t error = nova_audio_init(played, NULL);
    if (error != ESP_OK) {
        xTaskNotify(task, 2, eSetValueWithOverwrite);
        task = NULL;
        nova_voice_free(voice);
        nova_link_free(link);
        voice = NULL;
        link = NULL;
        vSemaphoreDelete(snapshot_lock);
        snapshot_lock = NULL;
        return error;
    }
    xTaskNotify(task, 1, eSetValueWithOverwrite);
    return ESP_OK;

fail:
    nova_voice_free(voice);
    nova_link_free(link);
    voice = NULL;
    link = NULL;
    vSemaphoreDelete(snapshot_lock);
    snapshot_lock = NULL;
    return ESP_ERR_NO_MEM;
}

void nova_service_network(int up)
{
    atomic_store(&network_up, !!up);
    if (up) atomic_fetch_add(&network_generation, 1);
}

void nova_service_bound(int bound)
{
    nova_net_set_bound(bound);
    atomic_store(&identity_bound, !!bound);
    atomic_fetch_add(&bound_version, 1);
}

void nova_service_press(void)
{
    power_board_raise();
    uint64_t now = ticks_ms(NULL);
    portENTER_CRITICAL(&press_lock);
    if (press_allowed && atomic_load(&network_up) && !atomic_load(&pause_requested)) {
        press_time = now;
        press_pending = 1;
    }
    portEXIT_CRITICAL(&press_lock);
}

void nova_service_wake(unsigned mean)
{
    power_board_raise();
    atomic_store(&wake_requested, mean + 1);
}

void nova_service_set_style(int gentleman)
{
    atomic_store(&style_failed, 0);
    if (!atomic_load(&style_connected)) {
        atomic_store(&style_pending, 0);
        atomic_store(&style_failed, 1);
        return;
    }
    atomic_store(&style_pending, gentleman ? 2 : 1);
}

void nova_service_set_quiet(int on)
{
    atomic_store(&quiet_failed, 0);
    if (!atomic_load(&quiet_connected)) {
        atomic_store(&quiet_pending, 0);
        atomic_store(&quiet_failed, 1);
        return;
    }
    atomic_store(&quiet_pending, on ? 2 : 1);
}

void nova_service_mute(int on)
{
    atomic_store(&mute_requested, !!on);
}

void nova_service_pause(int on)
{
    atomic_store(&pause_requested, !!on);
    if (!on) {
        atomic_store(&pause_acknowledged, 0);
    }
}

int nova_service_paused(void)
{
    return atomic_load(&pause_requested) && atomic_load(&pause_acknowledged);
}

void nova_service_get(nova_service_info *out)
{
    if (!out || !snapshot_lock) {
        return;
    }
    xSemaphoreTake(snapshot_lock, portMAX_DELAY);
    *out = snapshot;
    xSemaphoreGive(snapshot_lock);
    out->level = atomic_load(&mic_level);
}
