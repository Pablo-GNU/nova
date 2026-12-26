#include "nova/voice.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static void noop_play_start(void *ctx, uint32_t stream)
{
    (void)ctx;
    (void)stream;
}

static void noop_play(void *ctx, const int16_t *samples, size_t count)
{
    (void)ctx;
    (void)samples;
    (void)count;
}

static void noop_play_control(void *ctx)
{
    (void)ctx;
}

static void noop_mic(void *ctx, int on)
{
    (void)ctx;
    (void)on;
}

static void noop_changed(void *ctx)
{
    (void)ctx;
}

static int send_message(void *ctx, int type, const uint8_t *data, size_t len)
{
    (void)type;
    assert(len > 0);
    assert(data != NULL);
    ++*(int *)ctx;
    return 0;
}

static uint64_t clock_now(void *ctx)
{
    (void)ctx;
    return 1;
}

static int random_bytes(void *ctx, uint8_t *data, size_t len)
{
    (void)ctx;
    memset(data, 0, len);
    return 0;
}

static void mic_change(void *ctx, int on)
{
    int *values = ctx;
    values[1] = on;
}

static void test_accept(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    int values[2] = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = values;
    config.node = "test";
    config.send = send_message;
    config.mic = mic_change;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    assert(values[1] == 1);
    nova_voice_end(voice, 1);
    assert(values[1] == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    assert(values[0] == 2);
    nova_voice_free(voice);
}

typedef struct {
    unsigned sends;
    unsigned fail_at;
    unsigned mic_off;
    int mic;
    uint8_t frames[2][650];
    size_t lengths[2];
    unsigned frame_count;
} audio_fixture;

static int capture_send(void *ctx, int type, const uint8_t *data, size_t len)
{
    audio_fixture *fixture = ctx;
    ++fixture->sends;
    if (fixture->sends == fixture->fail_at) {
        return -1;
    }
    if (type == 2) {
        assert(fixture->frame_count < 2);
        assert(len <= sizeof(fixture->frames[0]));
        memcpy(fixture->frames[fixture->frame_count], data, len);
        fixture->lengths[fixture->frame_count++] = len;
    }
    return 0;
}

static void capture_mic(void *ctx, int on)
{
    audio_fixture *fixture = ctx;
    fixture->mic = on;
    if (!on) {
        ++fixture->mic_off;
    }
}

static int changed_count;

static void count_changed(void *ctx)
{
    (void)ctx;
    ++changed_count;
}

static void test_changed_once(void)
{
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_press(voice);
    assert(changed_count == 3);
    nova_voice_free(voice);
}

static uint64_t fake_ticks;

static uint64_t test_ticks(void *ctx)
{
    (void)ctx;
    return fake_ticks;
}

static int fail_random;

static int controlled_random(void *ctx, uint8_t *data, size_t len)
{
    if (fail_random) {
        return -1;
    }
    return random_bytes(ctx, data, len);
}

static void test_tick_random_retry(void)
{
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = controlled_random;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    fail_random = 1;
    nova_voice_tick(voice);
    assert(sends == 0);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    fail_random = 0;
    nova_voice_tick(voice);
    assert(sends == 1);
    nova_voice_free(voice);
}

static void test_cancel_random_retry(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = controlled_random;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    fail_random = 0;
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_press(voice);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    fail_random = 1;
    nova_voice_tick(voice);
    assert(sends == 2);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    fail_random = 0;
    nova_voice_tick(voice);
    assert(sends == 3);
    nova_voice_free(voice);
}

static void test_reject_after_cancel_restarts(void)
{
    static const char reject[] =
        "{\"v\":1,\"id\":\"reject\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.reject\",\"payload\":{\"reason\":\"busy\"}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_press(voice);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)reject, strlen(reject));
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    assert(sends == 1);
    nova_voice_tick(voice);
    assert(sends == 3);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_free(voice);
}

static void test_late_accept_cancelled(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    fake_ticks = 10000;
    nova_voice_tick(voice);
    assert(fixture.sends == 2);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    assert(fixture.sends == 2);
    nova_voice_tick(voice);
    assert(fixture.sends == 3);
    assert(fixture.mic == 0);
    nova_voice_press(voice);
    static const char old_accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":\"old\","
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":10,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    nova_voice_message(voice, 1, (const uint8_t *)old_accept, strlen(old_accept));
    assert(fixture.sends == 4);
    nova_voice_tick(voice);
    assert(fixture.sends == 5);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(fixture.mic == 0);
    nova_voice_free(voice);
}

static void test_required_callbacks(void)
{
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice_config invalid = config;
    invalid.node = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.send = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.mic = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.changed = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.now = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.ticks_ms = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.random = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.play_start = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.play = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.play_end = NULL;
    assert(nova_voice_new(&invalid) == NULL);
    invalid = config;
    invalid.play_stop = NULL;
    assert(nova_voice_new(&invalid) == NULL);
}

static void test_other_stream_ignored(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":77,\"reason\":\"error\"}}";
    static const char transcript[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":77,"
        "\"text\":\"other\",\"final\":true}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(fixture.mic == 1);
    nova_voice_end(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_message(voice, 1, (const uint8_t *)transcript, strlen(transcript));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    assert(nova_voice_status(voice)->transcript[0] == 0);
    nova_voice_free(voice);
}

static void test_transcript_utf8_boundary(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char prefix[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,\"text\":\"";
    char json[1400];
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    size_t pos = sizeof(prefix) - 1;
    memcpy(json, prefix, pos);
    memset(json + pos, 'x', 1023);
    pos += 1023;
    memcpy(json + pos, "\xe2\x82\xac", 3);
    pos += 3;
    static const char suffix[] = "\",\"final\":true}}";
    memcpy(json + pos, suffix, sizeof(suffix) - 1);
    pos += sizeof(suffix) - 1;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)json, pos);
    assert(strlen(nova_voice_status(voice)->transcript) == 1023);
    assert(nova_voice_status(voice)->transcript[1022] == 'x');
    nova_voice_free(voice);
}

static void test_last_frame_boundaries(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    const size_t counts[] = {0, 3, 320};
    int16_t samples[320];
    for (size_t i = 0; i < 320; ++i) {
        samples[i] = (int16_t)(i + 1);
    }
    for (size_t n = 0; n < 3; ++n) {
        audio_fixture fixture = {0};
        nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
        uint8_t expected[650] = {1, 1, 0, 0, 0, 9, 0, 0, 0, 0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = capture_send;
        config.mic = capture_mic;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        for (size_t i = 0; i < counts[n]; ++i) {
            expected[10 + 2 * i] = (uint8_t)(i + 1);
            expected[11 + 2 * i] = (uint8_t)((i + 1) >> 8);
        }
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_press(voice);
        nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
        nova_voice_mic(voice, samples, counts[n]);
        nova_voice_end(voice, 1);
        assert(fixture.frame_count == 1);
        assert(fixture.lengths[0] == 10 + 2 * counts[n]);
        assert(memcmp(fixture.frames[0], expected, fixture.lengths[0]) == 0);
        nova_voice_free(voice);
    }
}

static void test_disconnect_phases(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    for (unsigned phase = 0; phase < 3; ++phase) {
        audio_fixture fixture = {0};
        nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
        config.ctx = &fixture;
        config.node = "test";
        config.send = capture_send;
        config.mic = capture_mic;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_press(voice);
        if (phase) {
            nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
        }
        if (phase == 2) {
            nova_voice_end(voice, 1);
        }
        nova_voice_connected(voice, 0);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CONNECTION_LOST);
        assert(fixture.mic_off == (phase ? 1u : 0u));
        unsigned sends = fixture.sends;
        nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
        nova_voice_tick(voice);
        assert(fixture.sends == sends);
        nova_voice_free(voice);
    }
}

static void test_send_errors(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    for (unsigned phase = 0; phase < 4; ++phase) {
        audio_fixture fixture = {0};
        nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
        int16_t samples[321] = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = capture_send;
        config.mic = capture_mic;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        fixture.fail_at = phase ? 2 : 1;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_press(voice);
        if (phase) {
            nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
            if (phase == 1) {
                nova_voice_mic(voice, samples, 321);
            } else if (phase == 2) {
                nova_voice_end(voice, 1);
            } else {
                nova_voice_press(voice);
            }
            assert(fixture.mic_off == 1);
        }
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
        nova_voice_free(voice);
    }
}

static void test_reject(void)
{
    static const char reject[] =
        "{\"v\":1,\"id\":\"reject\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.reject\",\"payload\":{\"reason\":\"busy\"}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)reject, strlen(reject));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_REJECTED);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_free(voice);
}

static void test_error_after_wait_cancel(void)
{
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"ref\":\"00000000010000000000000000\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"00000000010000000000000000\"}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)error, strlen(error));
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(sends == 2);
    nova_voice_free(voice);
}

static void test_start_error(void)
{
    static const char other[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"other\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"other\"}}";
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"ref\":\"00000000010000000000000000\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"00000000010000000000000000\"}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)other, strlen(other));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_message(voice, 1, (const uint8_t *)error, strlen(error));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    static const char not_found[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"ref\":\"00000000010000000000000000\","
        "\"type\":\"error\",\"payload\":{\"code\":\"not_found\",\"message\":\"x\","
        "\"ref\":\"00000000010000000000000000\"}}";
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)not_found, strlen(not_found));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_turn_error(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char error[] =
        "{\"v\":1,\"id\":\"error\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"oops\","
        "\"ref\":\"voice-9\"}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    static const char queued[] =
        "{\"v\":1,\"id\":\"q\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"queued\"}}";
    static const char final[] =
        "{\"v\":1,\"id\":\"f\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"final\",\"text\":\"answer\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)queued, strlen(queued));
    nova_voice_message(voice, 1, (const uint8_t *)final, strlen(final));
    assert(strcmp(nova_voice_status(voice)->reply, "answer") == 0);
    nova_voice_message(voice, 1, (const uint8_t *)error, strlen(error));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_connected(voice, 0);
    assert(nova_voice_status(voice)->reply[0] == 0);
    assert(nova_voice_status(voice)->transcript[0] == 0);
    nova_voice_free(voice);
}

static void test_turn_final(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char reply[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"final\",\"text\":\"hello\"}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    static const char delta1[] =
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"delta\",\"text\":\"hel\"}}";
    static const char delta2[] =
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"delta\",\"text\":\"lo\"}}";
    uint32_t serial = nova_voice_status(voice)->reply_serial;
    assert(serial != 0);
    nova_voice_message(voice, 1, (const uint8_t *)delta1, strlen(delta1));
    nova_voice_message(voice, 1, (const uint8_t *)delta2, strlen(delta2));
    assert(nova_voice_status(voice)->reply_serial == serial);
    assert(strcmp(nova_voice_status(voice)->reply, "hello") == 0);
    nova_voice_message(voice, 1, (const uint8_t *)reply, strlen(reply));
    assert(strcmp(nova_voice_status(voice)->reply, "hello") == 0);
    fake_ticks = 10000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_message(voice, 1, (const uint8_t *)reply, strlen(reply));
    assert(nova_voice_status(voice)->reply[0] == 0);
    nova_voice_press(voice);
    static const char old_error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"voice-9\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)old_error, strlen(old_error));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    fixture.frame_count = 0;
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    fake_ticks += 60000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_TIMEOUT);
    nova_voice_free(voice);
}

static void test_cancelled_accept_timeout(void)
{
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_press(voice);
    nova_voice_press(voice);
    int before = changed_count;
    fake_ticks = 10000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    assert(changed_count == before);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_press(voice);
    nova_voice_press(voice);
    fake_ticks += 10000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_free(voice);
}

static void test_accept_timeout(void)
{
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    fake_ticks = 10000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_TIMEOUT);
    nova_voice_free(voice);
}

static void test_empty_transcript_timeout(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char transcript[] =
        "{\"v\":1,\"id\":\"text\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"\",\"final\":true}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)transcript, strlen(transcript));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    fake_ticks = 3000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NOTHING_HEARD);
    nova_voice_free(voice);
}

static void test_recording_timeout(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    fake_ticks = 30500;
    nova_voice_tick(voice);
    assert(fixture.mic == 0);
    assert(fixture.frame_count == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    nova_voice_free(voice);
}

static void test_listen_limit(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"end\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,\"reason\":\"limit\"}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(fixture.mic == 0);
    assert(fixture.sends == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    static const char error[] =
        "{\"v\":1,\"id\":\"end\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,\"reason\":\"error\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)error, strlen(error));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_voice_set(void)
{
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    assert(fixture.sends == 0);
    nova_voice_tick(voice);
    assert(fixture.sends == 1);
    nova_voice_tick(voice);
    assert(fixture.sends == 1);
    nova_voice_free(voice);
}

static void test_recording_cancel(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_press(voice);
    assert(changed_count == 3);
    assert(fixture.mic == 0);
    assert(fixture.sends == 2);
    assert(fixture.frame_count == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_frames(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    int16_t samples[321];
    uint8_t expected[650] = {1, 0, 0, 0, 0, 9, 0, 0, 0, 0};
    for (size_t i = 0; i < 321; ++i) {
        samples[i] = (int16_t)i;
    }
    for (size_t i = 0; i < 320; ++i) {
        expected[10 + 2 * i] = (uint8_t)i;
        expected[11 + 2 * i] = (uint8_t)(i >> 8);
    }
    config.ctx = &fixture;
    config.node = "test";
    config.send = capture_send;
    config.mic = capture_mic;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_mic(voice, samples, 321);
    nova_voice_end(voice, 1);
    assert(fixture.frame_count == 2);
    assert(fixture.lengths[0] == sizeof(expected));
    assert(memcmp(fixture.frames[0], expected, sizeof(expected)) == 0);
    const uint8_t last[] = {1, 1, 0, 0, 0, 9, 0, 0, 0, 1, 64, 1};
    assert(fixture.lengths[1] == sizeof(last));
    assert(memcmp(fixture.frames[1], last, sizeof(last)) == 0);
    nova_voice_free(voice);
}

static void test_cancel_while_waiting(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"reply\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_press(voice);
    assert(sends == 1);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    assert(sends == 1);
    nova_voice_tick(voice);
    assert(sends == 4);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_free(voice);
}

typedef struct {
    unsigned started;
    unsigned sends;
    unsigned fail_at;
    unsigned cancels;
    unsigned last_cancel_stream;
    unsigned last_listen_cancel_stream;
    unsigned done;
    unsigned last_done_stream;
    unsigned plays;
    unsigned stops;
    unsigned ends;
    int capture_all;
    int mic;
    int track_streams;
    int start_wake;
    nova_voice *voice;
    int mic_wake;
    int server_wait;
    int server_open;
    size_t count;
    int16_t samples[320];
    uint32_t stream;
    char events[64];
    size_t events_len;
} speaker_fixture;

static void start_speaker(void *ctx, uint32_t stream)
{
    speaker_fixture *fixture = ctx;
    ++fixture->started;
    fixture->stream = stream;
    fixture->events[fixture->events_len++] = 'A';
}

static void speaker_mic(void *ctx, int on)
{
    speaker_fixture *fixture = ctx;
    if (on) {
        assert(fixture->mic == 0);
        fixture->mic_wake = nova_voice_wake_turn(fixture->voice);
    }
    fixture->mic = on;
}

static void play_speaker(void *ctx, const int16_t *samples, size_t count)
{
    speaker_fixture *fixture = ctx;
    assert(count <= 320);
    ++fixture->plays;
    fixture->events[fixture->events_len++] = 'P';
    fixture->count = count;
    memcpy(fixture->samples, samples, count * sizeof(*samples));
}

static void stop_speaker(void *ctx)
{
    speaker_fixture *fixture = ctx;
    ++fixture->stops;
    fixture->events[fixture->events_len++] = 'S';
}

static void end_speaker(void *ctx)
{
    speaker_fixture *fixture = ctx;
    ++fixture->ends;
    fixture->events[fixture->events_len++] = 'E';
}

static int speaker_send(void *ctx, int type, const uint8_t *data, size_t len)
{
    speaker_fixture *fixture = ctx;
    char message[1025];
    if (type == 2) {
        if (fixture->track_streams && len > 1 && (data[1] & 1)) {
            fixture->server_open = 0;
        }
        return 0;
    }
    assert(type == 1);
    assert(len < sizeof(message));
    memcpy(message, data, len);
    message[len] = 0;
    ++fixture->sends;
    if (fixture->sends == fixture->fail_at) {
        return -1;
    }
    if (fixture->capture_all && strstr(message, "control.voice.set")) {
        fixture->events[fixture->events_len++] = 'V';
    }
    if (strstr(message, "control.listen.cancel")) {
        if (fixture->track_streams) {
            fixture->server_open = 0;
        }
        const char *id = strstr(message, "\"stream_id\":");
        assert(id != NULL);
        assert(sscanf(id, "\"stream_id\":%u", &fixture->last_listen_cancel_stream) == 1);
        if (fixture->capture_all) {
            fixture->events[fixture->events_len++] = 'I';
        }
    }
    if (strstr(message, "control.speak.cancel")) {
        const char *id = strstr(message, "\"stream_id\":");
        assert(id != NULL);
        assert(sscanf(id, "\"stream_id\":%u", &fixture->last_cancel_stream) == 1);
        ++fixture->cancels;
        fixture->events[fixture->events_len++] = 'C';
    }
    if (strstr(message, "control.speak.done")) {
        const char *id = strstr(message, "\"stream_id\":");
        assert(id != NULL);
        assert(sscanf(id, "\"stream_id\":%u", &fixture->last_done_stream) == 1);
        ++fixture->done;
        fixture->events[fixture->events_len++] = 'D';
    }
    if (strstr(message, "control.listen.start")) {
        const char *wake = strstr(message, "\"wake\"");
        fixture->start_wake = wake != NULL;
        if (wake) {
            assert(strncmp(wake, "\"wake\":true", strlen("\"wake\":true")) == 0);
        }
        if (fixture->track_streams) {
            assert(!fixture->server_open);
            fixture->server_wait = 1;
        }
        fixture->events[fixture->events_len++] = 'L';
    }
    return 0;
}

static void test_speak_start(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    assert(fixture.started == 1);
    assert(fixture.stream == 22);
    assert(nova_voice_status(voice)->reply_serial == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    assert(strcmp(nova_voice_status(voice)->reply, "hello") == 0);
    nova_voice_free(voice);
}

static void test_unsupported_speak(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"opus\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    assert(fixture.started == 0);
    assert(fixture.cancels == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_tick(voice);
    assert(fixture.cancels == 1);
    static const char good[] =
        "{\"v\":1,\"id\":\"g\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":31,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"good\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)good, strlen(good));
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_tick(voice);
    static const char bad_rate[] =
        "{\"v\":1,\"id\":\"r\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":44,\"codec\":\"pcm16\",\"sample_rate\":8000,\"text\":\"x\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)bad_rate, strlen(bad_rate));
    assert(fixture.started == 1);
    nova_voice_tick(voice);
    assert(fixture.cancels == 3);
    assert(fixture.last_cancel_stream == 44);
    nova_voice_free(voice);
}

static void test_speak_frames(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const uint8_t frame[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 0, 0x34, 0x12, 0xfe, 0xff};
    static const uint8_t other[] = {1, 0, 0, 0, 0, 99, 0, 0, 0, 0, 0, 0};
    static const uint8_t gap[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 2, 0, 0};
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 2, other, sizeof(other));
    assert(fixture.plays == 0);
    nova_voice_message(voice, 2, frame, sizeof(frame));
    assert(fixture.plays == 1);
    assert(fixture.count == 2);
    assert(fixture.samples[0] == 0x1234);
    assert(fixture.samples[1] == -2);
    nova_voice_message(voice, 2, gap, sizeof(gap));
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_tick(voice);
    assert(fixture.cancels == 1);
    assert(fixture.events_len == 4);
    assert(memcmp(fixture.events, "APSC", 4) == 0);
    nova_voice_free(voice);
}

static void test_speak_drain_done(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    static const uint8_t last[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0};
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 2, last, sizeof(last));
    assert(fixture.ends == 1);
    nova_voice_played(voice, 22, 1);
    nova_voice_tick(voice);
    assert(fixture.done == 0);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(fixture.ends == 1);
    assert(fixture.done == 0);
    nova_voice_tick(voice);
    assert(fixture.done == 1);
    assert(fixture.events_len == 3);
    assert(memcmp(fixture.events, "AED", 3) == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_speak_interrupted(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char *ends[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"cancelled\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"error\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"superseded\"}}"
    };
    static const uint8_t frame[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    for (size_t i = 0; i < 3; ++i) {
        speaker_fixture fixture = {0};
        nova_voice_config config = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = speaker_send;
        config.mic = noop_mic;
        config.play_start = start_speaker;
        config.play = play_speaker;
        config.play_end = end_speaker;
        config.play_stop = stop_speaker;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
        if (i != 1) {
            nova_voice_message(voice, 2, frame, sizeof(frame));
            assert(fixture.plays == 1);
        }
        nova_voice_message(voice, 1, (const uint8_t *)ends[i], strlen(ends[i]));
        assert(fixture.stops == 1);
        assert(fixture.ends == 0);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason ==
            (i == 1 ? NOVA_VOICE_REASON_CORE_ERROR : NOVA_VOICE_REASON_NONE));
        nova_voice_played(voice, 22, 1);
        nova_voice_tick(voice);
        assert(fixture.done == 0);
        nova_voice_free(voice);
    }
}

static void test_chained_speak(int separate_ticks)
{
    static const char *starts[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"a\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"b\"}}"
    };
    static const char *ends[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":23}}"
    };
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_message(voice, 1, (const uint8_t *)starts[0], strlen(starts[0]));
    nova_voice_message(voice, 1, (const uint8_t *)ends[0], strlen(ends[0]));
    nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
    assert(fixture.started == 2);
    assert(changed_count == 2);
    nova_voice_played(voice, 22, 1);
    assert(fixture.done == 0);
    if (separate_ticks) {
        nova_voice_tick(voice);
        assert(fixture.done == 1);
        assert(fixture.last_done_stream == 22);
    }
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    nova_voice_message(voice, 1, (const uint8_t *)ends[1], strlen(ends[1]));
    nova_voice_played(voice, 23, 1);
    nova_voice_tick(voice);
    assert(fixture.done == (unsigned)(separate_ticks ? 2 : 1));
    assert(fixture.last_done_stream == 23);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_speak_interrupt(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = controlled_random;
    fail_random = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_press(voice);
    assert(fixture.events_len == 2);
    assert(memcmp(fixture.events, "AS", 2) == 0);
    fail_random = 1;
    nova_voice_tick(voice);
    assert(fixture.events_len == 2);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    fail_random = 0;
    nova_voice_tick(voice);
    assert(fixture.events_len == 4);
    assert(memcmp(fixture.events, "ASCL", 4) == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    static const char not_found[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"ref\":\"00000000010000000000000000\","
        "\"type\":\"error\",\"payload\":{\"code\":\"not_found\",\"message\":\"gone\","
        "\"ref\":\"00000000010000000000000000\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)not_found, strlen(not_found));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_free(voice);
}

static void test_speak_player_failure(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_played(voice, 22, 0);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_PLAYBACK);
    nova_voice_tick(voice);
    assert(fixture.cancels == 1);
    assert(fixture.done == 0);
    nova_voice_free(voice);
}

static void test_speak_timeouts(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    static const uint8_t frames[][12] = {
        {1, 0, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0},
        {1, 1, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0}
    };
    for (unsigned drain = 0; drain < 2; ++drain) {
        speaker_fixture fixture = {0};
        nova_voice_config config = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = speaker_send;
        config.mic = noop_mic;
        config.play_start = start_speaker;
        config.play = play_speaker;
        config.play_end = end_speaker;
        config.play_stop = stop_speaker;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = test_ticks;
        config.random = random_bytes;
        fake_ticks = 0;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_tick(voice);
        nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
        fake_ticks = 59000;
        nova_voice_message(voice, 2, frames[drain], sizeof(frames[drain]));
        if (drain) {
            nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
        }
        fake_ticks = 60000;
        nova_voice_tick(voice);
        assert(fixture.stops == 0);
        fake_ticks = 119000;
        nova_voice_tick(voice);
        assert(fixture.stops == 1);
        assert(fixture.cancels == (drain ? 0u : 1u));
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason ==
            (drain ? NOVA_VOICE_REASON_PLAYBACK : NOVA_VOICE_REASON_TIMEOUT));
        nova_voice_free(voice);
    }
}

static void test_text_while_speaking(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char *deltas[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"delta\",\"text\":\"hel\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"delta\",\"text\":\"lo\"}}"
    };
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"replacement\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)deltas[0], strlen(deltas[0]));
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 1, (const uint8_t *)deltas[1], strlen(deltas[1]));
    assert(strcmp(nova_voice_status(voice)->reply, "hello") == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    fake_ticks = 179999;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    fake_ticks = 180000;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_TIMEOUT);
    static const char final[] =
        "{\"v\":1,\"id\":\"f\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"final\",\"text\":\"final answer\"}}";
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    int changed_before_final = changed_count;
    nova_voice_message(voice, 1, (const uint8_t *)final, strlen(final));
    assert(changed_count == changed_before_final);
    assert(strcmp(nova_voice_status(voice)->reply, "final answer") == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_speak_disconnect(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_connected(voice, 0);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CONNECTION_LOST);
    nova_voice_tick(voice);
    assert(fixture.done == 0);
    assert(fixture.cancels == 0);
    nova_voice_free(voice);
}

static void test_speak_during_listening(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char accept[] =
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = speaker_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    assert(fixture.started == 0);
    assert(fixture.cancels == 0);
    nova_voice_tick(voice);
    assert(fixture.cancels == 1);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    assert(fixture.mic == 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_tick(voice);
    assert(fixture.cancels == 2);
    assert(fixture.mic == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_connected(voice, 0);
    assert(fixture.mic == 0);
    nova_voice_free(voice);
}

static void test_dismissed_turn_speak(void)
{
    static const char accept[] =
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char queued[] =
        "{\"v\":1,\"id\":\"q\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"queued\"}}";
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_end(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)queued, strlen(queued));
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    assert(fixture.started == 0);
    nova_voice_tick(voice);
    assert(fixture.cancels == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_speak_end_before_last(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"partial\"}}";
    static const uint8_t last[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0};
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(fixture.ends == 1);
    nova_voice_message(voice, 2, last, sizeof(last));
    assert(fixture.ends == 1);
    nova_voice_played(voice, 22, 1);
    nova_voice_tick(voice);
    assert(fixture.done == 1);
    nova_voice_free(voice);
}

static void test_cancel_chained_speak(void)
{
    static const char *starts[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"a\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"b\"}}"
    };
    static const char *ends[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":23,\"reason\":\"cancelled\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":23}}"
    };
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)starts[0], strlen(starts[0]));
    nova_voice_message(voice, 1, (const uint8_t *)ends[0], strlen(ends[0]));
    nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
    nova_voice_message(voice, 1, (const uint8_t *)ends[1], strlen(ends[1]));
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
    nova_voice_message(voice, 1, (const uint8_t *)ends[2], strlen(ends[2]));
    nova_voice_played(voice, 23, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_bad_speak_frames(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const uint8_t good[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    static const uint8_t odd[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 0, 1};
    for (unsigned repeat = 0; repeat < 2; ++repeat) {
        speaker_fixture fixture = {0};
        nova_voice_config config = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = speaker_send;
        config.mic = noop_mic;
        config.play_start = start_speaker;
        config.play = play_speaker;
        config.play_end = end_speaker;
        config.play_stop = stop_speaker;
        config.changed = noop_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
        if (repeat) {
            nova_voice_message(voice, 2, good, sizeof(good));
        }
        nova_voice_message(voice, 2, repeat ? good : odd, repeat ? sizeof(good) : sizeof(odd));
        assert(fixture.stops == 1);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
        unsigned plays = fixture.plays;
        nova_voice_message(voice, 2, good, sizeof(good));
        assert(fixture.plays == plays);
        nova_voice_tick(voice);
        assert(fixture.cancels == 1);
        nova_voice_free(voice);
    }
}

static void test_old_drain_timeout(void)
{
    static const char *starts[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"a\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"b\"}}"
    };
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    static const uint8_t frame[] = {1, 0, 0, 0, 0, 23, 0, 0, 0, 0, 1, 0};
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)starts[0], strlen(starts[0]));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
    fake_ticks = 59000;
    nova_voice_message(voice, 2, frame, sizeof(frame));
    fake_ticks = 60000;
    nova_voice_tick(voice);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_PLAYBACK);
    nova_voice_free(voice);
}

static void test_player_failure_after_end_and_unknown(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_played(voice, 0, 0);
    assert(fixture.stops == 0);
    nova_voice_played(voice, 77, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_played(voice, 22, 0);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_PLAYBACK);
    nova_voice_tick(voice);
    assert(fixture.cancels == 0);
    assert(fixture.done == 0);
    nova_voice_free(voice);
}

static void test_interrupt_after_speak_end(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_press(voice);
    nova_voice_tick(voice);
    assert(fixture.cancels == 0);
    assert(fixture.events_len == 4);
    assert(memcmp(fixture.events, "AESL", 4) == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    nova_voice_free(voice);
}

static void test_three_chained_streams(void)
{
    static const char *starts[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"a\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"b\"}}",
        "{\"v\":1,\"id\":\"c\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":24,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"c\"}}"
    };
    static const char *ends[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":23}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":24}}"
    };
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    for (size_t i = 0; i < 3; ++i) {
        nova_voice_message(voice, 1, (const uint8_t *)starts[i], strlen(starts[i]));
        nova_voice_message(voice, 1, (const uint8_t *)ends[i], strlen(ends[i]));
    }
    assert(fixture.started == 3);
    assert(changed_count == 2);
    nova_voice_played(voice, 22, 1);
    nova_voice_played(voice, 23, 1);
    nova_voice_played(voice, 24, 1);
    nova_voice_tick(voice);
    assert(fixture.done == 1);
    assert(fixture.last_done_stream == 24);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_message(voice, 1, (const uint8_t *)starts[0], strlen(starts[0]));
    nova_voice_message(voice, 1, (const uint8_t *)ends[0], strlen(ends[0]));
    nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
    nova_voice_connected(voice, 0);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CONNECTION_LOST);
    nova_voice_tick(voice);
    assert(fixture.done == 1);
    nova_voice_free(voice);
}

static void test_all_pending_slots_retry(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":31,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":31}}";
    static const char accept[] =
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";
    static const char bad[] =
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"opus\",\"sample_rate\":16000,\"text\":\"bad\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = controlled_random;
    fail_random = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
    nova_voice_played(voice, 31, 1);
    nova_voice_press(voice);
    nova_voice_press(voice);
    nova_voice_message(voice, 1, (const uint8_t *)accept, strlen(accept));
    nova_voice_message(voice, 1, (const uint8_t *)bad, strlen(bad));
    fixture.events_len = 0;
    fixture.capture_all = 1;
    fail_random = 1;
    nova_voice_tick(voice);
    assert(fixture.events_len == 0);
    fail_random = 0;
    nova_voice_tick(voice);
    assert(fixture.events_len == 4);
    assert(memcmp(fixture.events, "VICD", 4) == 0);
    assert(fixture.last_done_stream == 31);
    nova_voice_free(voice);
}

static void test_newest_cancel_slots(void)
{
    static const char *accept[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":10,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}"
    };
    static const char *speak[] = {
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"opus\",\"sample_rate\":16000,\"text\":\"x\"}}",
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"opus\",\"sample_rate\":16000,\"text\":\"x\"}}"
    };
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = noop_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    for (size_t i = 0; i < 2; ++i) {
        nova_voice_message(voice, 1, (const uint8_t *)accept[i], strlen(accept[i]));
        nova_voice_message(voice, 1, (const uint8_t *)speak[i], strlen(speak[i]));
    }
    nova_voice_tick(voice);
    assert(fixture.last_listen_cancel_stream == 10);
    assert(fixture.cancels == 1);
    assert(fixture.last_cancel_stream == 23);
    nova_voice_free(voice);
}

static void test_speaking_send_failure(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hello\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = speaker_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = noop_changed;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    fixture.fail_at = 1;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    nova_voice_message(voice, 1, (const uint8_t *)start, strlen(start));
    nova_voice_tick(voice);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_cancelled_wait_with_notice(void)
{
    static const char notice[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"notice\"}}";
    static const char end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
    static const char *replies[] = {
        "{\"v\":1,\"id\":\"r\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.reject\",\"payload\":{\"reason\":\"busy\"}}",
        NULL,
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
        "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"ref\":\"00000000010000000000000000\",\"type\":\"error\","
        "\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"00000000010000000000000000\"}}"
    };
    unsigned failures = 0;
    for (size_t i = 0; i < 4; ++i) {
        speaker_fixture fixture = {0};
        nova_voice_config config = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = speaker_send;
        config.mic = speaker_mic;
        config.play_start = start_speaker;
        config.play = play_speaker;
        config.play_end = end_speaker;
        config.play_stop = stop_speaker;
        config.changed = count_changed;
        config.now = clock_now;
        config.ticks_ms = test_ticks;
        config.random = random_bytes;
        fake_ticks = 0;
        changed_count = 0;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_tick(voice);
        nova_voice_press(voice);
        nova_voice_press(voice);
        nova_voice_message(voice, 1, (const uint8_t *)notice, strlen(notice));
        int changes = changed_count;
        if (replies[i]) {
            nova_voice_message(voice, 1, (const uint8_t *)replies[i], strlen(replies[i]));
        } else {
            fake_ticks = 10000;
            nova_voice_tick(voice);
        }
        if (nova_voice_status(voice)->state != NOVA_VOICE_SPEAKING || fixture.stops ||
            changed_count != changes) {
            fprintf(stderr, "cancelled wait case %zu changed playback\n", i);
            ++failures;
            nova_voice_free(voice);
            continue;
        }
        nova_voice_message(voice, 1, (const uint8_t *)end, strlen(end));
        nova_voice_played(voice, 22, 1);
        nova_voice_tick(voice);
        assert(fixture.ends == 1);
        assert(fixture.done == 1);
        assert(fixture.stops == 0);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        if (i == 2) {
            assert(fixture.last_listen_cancel_stream == 9);
        }
        nova_voice_free(voice);
    }
    assert(failures == 0);
}

static void test_multiple_speaking_presses(void)
{
    static const char *starts[] = {
        "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"a\"}}",
        "{\"v\":1,\"id\":\"b\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"b\"}}"
    };
    unsigned failures = 0;
    for (size_t i = 0; i < 3; ++i) {
        speaker_fixture fixture = {0};
        nova_voice_config config = {0};
        config.ctx = &fixture;
        config.node = "test";
        config.send = speaker_send;
        config.mic = speaker_mic;
        config.play_start = start_speaker;
        config.play = play_speaker;
        config.play_end = end_speaker;
        config.play_stop = stop_speaker;
        config.changed = count_changed;
        config.now = clock_now;
        config.ticks_ms = clock_now;
        config.random = random_bytes;
        changed_count = 0;
        nova_voice *voice = nova_voice_new(&config);
        assert(voice != NULL);
        nova_voice_connected(voice, 1);
        nova_voice_tick(voice);
        nova_voice_message(voice, 1, (const uint8_t *)starts[0], strlen(starts[0]));
        nova_voice_press(voice);
        nova_voice_press(voice);
        if (i == 1) {
            nova_voice_press(voice);
        }
        if (i == 2) {
            nova_voice_message(voice, 1, (const uint8_t *)starts[1], strlen(starts[1]));
        }
        nova_voice_tick(voice);
        const char *expected = i == 2 ? "ASASCL" : "ASCL";
        size_t expected_len = strlen(expected);
        if (nova_voice_status(voice)->state != NOVA_VOICE_LISTENING ||
            fixture.events_len != expected_len ||
            memcmp(fixture.events, expected, expected_len) || fixture.cancels != 1 ||
            fixture.last_cancel_stream != (i == 2 ? 23u : 22u) ||
            changed_count != (i == 2 ? 6 : 4)) {
            fprintf(stderr, "multiple press case %zu incorrect ordering or state\n", i);
            ++failures;
        }
        nova_voice_free(voice);
    }
    assert(failures == 0);
}

static const char overlap_notice[] =
    "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
    "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":0,"
    "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"notice\"}}";
static const char overlap_notice_end[] =
    "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
    "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22}}";
static const char overlap_accept[] =
    "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"ref\":null,"
    "\"type\":\"control.listen.accept\",\"payload\":{\"stream_id\":9,"
    "\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}}";

static void overlap_message(nova_voice *voice, const char *message)
{
    nova_voice_message(voice, 1, (const uint8_t *)message, strlen(message));
}

static nova_voice *overlap_connected(speaker_fixture *fixture)
{
    nova_voice_config config = {0};
    config.ctx = fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = speaker_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    changed_count = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    fixture->voice = voice;
    nova_voice_connected(voice, 1);
    nova_voice_tick(voice);
    return voice;
}

static nova_voice *overlap_open_turn(speaker_fixture *fixture)
{
    nova_voice *voice = overlap_connected(fixture);
    nova_voice_press(voice);
    overlap_message(voice, overlap_accept);
    nova_voice_end(voice, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    return voice;
}

static void test_completed_transcript_notice_returns_idle(void)
{
    static const char *transcripts[] = {
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"hello\",\"final\":true}}",
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"\",\"final\":true}}"
    };
    for (size_t i = 0; i < 2; i++) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, transcripts[i]);
        overlap_message(voice, overlap_notice);
        assert(nova_voice_status(voice)->notice == 1);
        overlap_message(voice, overlap_notice_end);
        nova_voice_played(voice, 22, 1);
        assert(nova_voice_status(voice)->notice == 0);
        if (nova_voice_status(voice)->state != NOVA_VOICE_IDLE ||
            nova_voice_status(voice)->reason != NOVA_VOICE_REASON_NONE) {
            fprintf(stderr, "completed transcript notice case %zu did not return idle\n", i);
            assert(0);
        }
        nova_voice_free(voice);
    }
}

static void test_notice_turn_identity_and_late_speech(void)
{
    static const char transcript[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"hello\",\"final\":true}}";
    static const char queued[] =
        "{\"v\":1,\"id\":\"q\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"queued\"}}";
    static const char early[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,"
        "\"reason\":\"cancelled\"}}";
    static const char late[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":23,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"answer\"}}";
    static const char late_end[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":23}}";
    for (size_t i = 0; i < 3; i++) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, transcript);
        if (i == 1) {
            overlap_message(voice, queued);
        }
        overlap_message(voice, overlap_notice);
        if (i == 2) {
            overlap_message(voice, early);
        } else {
            overlap_message(voice, overlap_notice_end);
            nova_voice_played(voice, 22, 1);
        }
        assert(nova_voice_status(voice)->state ==
            (i == 1 ? NOVA_VOICE_THINKING : NOVA_VOICE_IDLE));
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        if (i == 0) {
            overlap_message(voice, late);
            assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
            overlap_message(voice, late_end);
            nova_voice_played(voice, 23, 1);
            assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        }
        nova_voice_free(voice);
    }
}

static void test_notice_preserves_open_turn(void)
{
    static const char transcript[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"hello\",\"final\":true}}";
    static const char reply[] =
        "{\"v\":1,\"id\":\"f\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"final\",\"text\":\"answer\"}}";
    unsigned failures = 0;
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    overlap_message(voice, overlap_notice);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    overlap_message(voice, transcript);
    if (nova_voice_status(voice)->reply[0] != 0) {
        fprintf(stderr, "notice text leaked into reply\n");
        ++failures;
    }
    if (strcmp(nova_voice_status(voice)->transcript, "hello")) {
        fprintf(stderr, "transcript dropped during notice\n");
        ++failures;
    }
    if (nova_voice_status(voice)->state != NOVA_VOICE_THINKING) {
        fprintf(stderr, "open turn lost after notice drained\n");
        ++failures;
    }
    overlap_message(voice, reply);
    assert(strcmp(nova_voice_status(voice)->reply, "answer") == 0);
    nova_voice_free(voice);
    assert(failures == 0);
}

static void test_notice_resume_after_interruption(void)
{
    static const char *ends[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"error\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"cancelled\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"superseded\"}}"
    };
    for (size_t i = 0; i < 3; ++i) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, overlap_notice);
        overlap_message(voice, ends[i]);
        assert(fixture.stops == 1);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        nova_voice_tick(voice);
        assert(fixture.done == 0);
        nova_voice_free(voice);
    }
}

static void test_notice_turn_deadlines(void)
{
    static const char *messages[] = {
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"\",\"final\":true}}",
        "{\"v\":1,\"id\":\"f\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\","
        "\"kind\":\"final\",\"text\":\"answer\"}}"
    };
    for (size_t i = 0; i < 2; ++i) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, overlap_notice);
        overlap_message(voice, messages[i]);
        fake_ticks = 50000;
        nova_voice_tick(voice);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
        overlap_message(voice, overlap_notice_end);
        nova_voice_played(voice, 22, 1);
        if (i) {
            assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
            fake_ticks += 9999;
            nova_voice_tick(voice);
            assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
            ++fake_ticks;
            nova_voice_tick(voice);
        }
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        nova_voice_free(voice);
    }
}

static void test_listen_error_during_notice(void)
{
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,\"reason\":\"error\"}}";
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    overlap_message(voice, overlap_notice);
    overlap_message(voice, error);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    assert(fixture.stops == 0);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_unowned_speech_returns_idle(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"other\"}}";
    speaker_fixture fixture = {0};
    nova_voice_config config = {0};
    config.ctx = &fixture;
    config.node = "test";
    config.send = speaker_send;
    config.mic = speaker_mic;
    config.play_start = start_speaker;
    config.play = play_speaker;
    config.play_end = end_speaker;
    config.play_stop = stop_speaker;
    config.changed = count_changed;
    config.now = clock_now;
    config.ticks_ms = test_ticks;
    config.random = random_bytes;
    fake_ticks = 0;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    nova_voice_connected(voice, 1);
    overlap_message(voice, start);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_free(voice);
}

static void test_turn_failure_during_speech(void)
{
    static const char queued[] =
        "{\"v\":1,\"id\":\"q\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"queued\"}}";
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"answer\"}}";
    static const char *failures[] = {
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\",\"kind\":\"error\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"control.text.reply\",\"payload\":{\"ref\":\"voice-9\",\"kind\":\"final\","
        "\"aborted\":true}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"error\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"final\",\"aborted\":true}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
        "\"origin\":\"test\",\"kind\":\"cancelled\"}}",
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"voice-9\"}}"
    };
    unsigned failed = 0;
    for (size_t i = 0; i < sizeof(failures) / sizeof(failures[0]); ++i) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, queued);
        overlap_message(voice, start);
        int changes = changed_count;
        overlap_message(voice, failures[i]);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
        assert(fixture.stops == 0);
        assert(changed_count == changes);
        overlap_message(voice, overlap_notice_end);
        nova_voice_played(voice, 22, 1);
        if (nova_voice_status(voice)->state != NOVA_VOICE_IDLE ||
            nova_voice_status(voice)->reason != NOVA_VOICE_REASON_CORE_ERROR) {
            fprintf(stderr, "speech turn failure case %zu did not report core error\n", i);
            ++failed;
        }
        nova_voice_tick(voice);
        assert(fixture.done == 1);
        nova_voice_free(voice);
    }
    assert(failed == 0);
}

static void test_notice_cancel_after_turn_error(void)
{
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,\"reason\":\"error\"}}";
    static const char cancelled[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"cancelled\"}}";
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    overlap_message(voice, overlap_notice);
    overlap_message(voice, error);
    overlap_message(voice, cancelled);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_failed_speech_closes_turn(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"answer\"}}";
    static const uint8_t gap[] = {1, 0, 0, 0, 0, 22, 0, 0, 0, 1, 0, 0};
    unsigned failed = 0;
    for (size_t i = 0; i < 3; ++i) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        overlap_message(voice, start);
        if (i == 0) {
            nova_voice_message(voice, 2, gap, sizeof(gap));
        } else if (i == 1) {
            nova_voice_played(voice, 22, 0);
        } else {
            fake_ticks = 60000;
            nova_voice_tick(voice);
        }
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        nova_voice_tick(voice);
        overlap_message(voice, overlap_notice);
        overlap_message(voice, overlap_notice_end);
        nova_voice_played(voice, 22, 1);
        if (nova_voice_status(voice)->state != NOVA_VOICE_IDLE) {
            fprintf(stderr, "speech error case %zu left the turn open\n", i);
            ++failed;
        }
        nova_voice_free(voice);
    }
    assert(failed == 0);
}

static void test_notice_after_listen_limit(void)
{
    static const char limit[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,\"reason\":\"limit\"}}";
    static const char transcript[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"hello\",\"final\":true}}";
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    nova_voice_press(voice);
    overlap_message(voice, overlap_accept);
    overlap_message(voice, limit);
    assert(fixture.mic == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    overlap_message(voice, overlap_notice);
    overlap_message(voice, transcript);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(strcmp(nova_voice_status(voice)->transcript, "hello") == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_own_speech_interruption_closes_turn(void)
{
    static const char start[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"answer\"}}";
    static const char cancelled[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,\"reason\":\"cancelled\"}}";
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    overlap_message(voice, start);
    overlap_message(voice, cancelled);
    assert(fixture.stops == 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    overlap_message(voice, overlap_notice);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_notice_preserves_transcript_deadline(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    overlap_message(voice, overlap_notice);
    fake_ticks = 50000;
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    fake_ticks += 59999;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    ++fake_ticks;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_TIMEOUT);
    nova_voice_free(voice);
}

static void test_cancelled_listen_closes_turn(void)
{
    static const char cancelled[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,"
        "\"reason\":\"cancelled\"}}";
    unsigned failed = 0;
    for (size_t i = 0; i < 2; ++i) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        if (i) {
            overlap_message(voice, overlap_notice);
        }
        overlap_message(voice, cancelled);
        if (i) {
            assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
            assert(fixture.stops == 0);
            overlap_message(voice, overlap_notice_end);
            nova_voice_played(voice, 22, 1);
        }
        if (nova_voice_status(voice)->state != NOVA_VOICE_IDLE ||
            nova_voice_status(voice)->reason != NOVA_VOICE_REASON_NONE) {
            fprintf(stderr, "cancelled listening case %zu left turn open\n", i);
            ++failed;
        }
        nova_voice_free(voice);
    }
    assert(failed == 0);
}

static void test_mute_and_external_start(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    nova_voice_mute(voice, 1);
    assert(nova_voice_status(voice)->muted == 1);
    nova_voice_press(voice);
    assert(nova_voice_start(voice) == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(fixture.mic == 0);
    nova_voice_connected(voice, 0);
    nova_voice_connected(voice, 1);
    assert(nova_voice_status(voice)->muted == 1);
    nova_voice_mute(voice, 0);
    assert(nova_voice_start(voice) == 1);
    assert(nova_voice_start(voice) == 0);
    nova_voice_tick(voice);
    overlap_message(voice, overlap_accept);
    assert(fixture.mic == 1);
    nova_voice_mute(voice, 1);
    assert(fixture.mic == 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_mute(voice, 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_mute_late_accept_and_speech(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    nova_voice_press(voice);
    nova_voice_mute(voice, 1);
    overlap_message(voice, overlap_accept);
    assert(fixture.mic == 0);
    nova_voice_tick(voice);
    assert(fixture.last_listen_cancel_stream == 9);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    overlap_message(voice, overlap_notice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    nova_voice_press(voice);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(fixture.mic == 0);
    nova_voice_free(voice);
}

static const char follow_queued[] =
    "{\"v\":1,\"id\":\"q\",\"node\":\"core\",\"ref\":\"voice-9\","
    "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
    "\"origin\":\"test\",\"kind\":\"queued\"}}";
static const char follow_final[] =
    "{\"v\":1,\"id\":\"f\",\"node\":\"core\",\"ref\":null,"
    "\"type\":\"control.turn.event\",\"payload\":{\"turn_id\":42,"
    "\"origin\":\"test\",\"kind\":\"final\",\"text\":\"answer\"}}";
static const char follow_speak[] =
    "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
    "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":42,"
    "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"answer\"}}";

static void finish_follow_reply(nova_voice *voice)
{
    static const uint8_t frame[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    overlap_message(voice, follow_queued);
    overlap_message(voice, follow_speak);
    nova_voice_message(voice, 2, frame, sizeof(frame));
    overlap_message(voice, follow_final);
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
}

static void test_follow_boundary(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    nova_voice_follow_up(voice, 1);
    assert(!nova_voice_follow_waiting(voice));
    finish_follow_reply(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_follow_waiting(voice));
    fake_ticks += 299;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_follow_waiting(voice));
    ++fake_ticks;
    fixture.start_wake = 1;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(!fixture.start_wake);
    assert(!nova_voice_follow_waiting(voice));
    assert(nova_voice_status(voice)->follow_up == 1);
    overlap_message(voice, overlap_accept);
    nova_voice_end(voice, 0);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    assert(nova_voice_status(voice)->follow_up == 0);
    nova_voice_free(voice);
}

static void test_external_start_send_failure(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    fixture.fail_at = fixture.sends + 1;
    assert(nova_voice_start(voice) == 1);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
    nova_voice_free(voice);
}

static void test_follow_limit(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    nova_voice_follow_up(voice, 1);
    for (unsigned i = 0; i < 11; ++i) {
        fixture.events_len = 0;
        finish_follow_reply(voice);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        fake_ticks += 300;
        nova_voice_tick(voice);
        if (i == 10) {
            assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
            break;
        }
        assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
        assert(nova_voice_status(voice)->follow_up == 1);
        overlap_message(voice, overlap_accept);
        nova_voice_end(voice, 1);
    }
    nova_voice_press(voice);
    overlap_message(voice, overlap_accept);
    nova_voice_end(voice, 1);
    fixture.events_len = 0;
    finish_follow_reply(voice);
    fake_ticks += 300;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->follow_up == 1);
    nova_voice_free(voice);
}

static void test_follow_wait_cancel(void)
{
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"voice-9\"}}";
    for (int action = 0; action < 7; ++action) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        nova_voice_follow_up(voice, 1);
        finish_follow_reply(voice);
        if (action == 0) {
            fixture.events_len = 0;
            nova_voice_press(voice);
            assert(fixture.events_len == 1 && fixture.events[0] == 'L');
            assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
        } else if (action == 1) {
            nova_voice_mute(voice, 1);
        } else if (action == 2) {
            nova_voice_connected(voice, 0);
        } else if (action == 3) {
            overlap_message(voice, overlap_notice);
        } else if (action == 4) {
            nova_voice_follow_up(voice, 0);
        } else if (action == 5) {
            overlap_message(voice, error);
        } else {
            fixture.fail_at = fixture.sends + 1;
            nova_voice_tick(voice);
            assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CORE_ERROR);
        }
        fake_ticks += 300;
        unsigned before = fixture.sends;
        nova_voice_tick(voice);
        assert(fixture.sends <= before + 1);
        if (action != 0) {
            assert(nova_voice_status(voice)->state != NOVA_VOICE_LISTENING);
        } else {
            assert(nova_voice_status(voice)->follow_up == 0);
            for (size_t i = 1; i < fixture.events_len; ++i) {
                assert(fixture.events[i] != 'L');
            }
        }
        nova_voice_free(voice);
    }
}

static void test_follow_press_cancellation(void)
{
    for (int mode = 0; mode < 3; ++mode) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_connected(&fixture);
        nova_voice_follow_up(voice, 1);
        nova_voice_press(voice);
        overlap_message(voice, overlap_accept);
        if (mode > 0) {
            nova_voice_end(voice, 1);
        }
        if (mode == 2) {
            overlap_message(voice, follow_queued);
            overlap_message(voice, follow_speak);
        }
        nova_voice_press(voice);
        nova_voice_tick(voice);
        fake_ticks += 300;
        nova_voice_tick(voice);
        assert(nova_voice_status(voice)->follow_up == 0);
        if (mode != 2) {
            assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        }
        nova_voice_free(voice);
    }
}

static void test_follow_final_after_playback(void)
{
    static const uint8_t frame[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    nova_voice_follow_up(voice, 1);
    overlap_message(voice, follow_queued);
    overlap_message(voice, follow_speak);
    nova_voice_message(voice, 2, frame, sizeof(frame));
    overlap_message(voice, overlap_notice_end);
    nova_voice_played(voice, 22, 1);
    fake_ticks += 500;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    overlap_message(voice, follow_final);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    fake_ticks += 299;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    ++fake_ticks;
    int before = changed_count;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->follow_up == 1);
    assert(changed_count > before);
    before = changed_count;
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->follow_up == 0);
    assert(changed_count > before);
    nova_voice_free(voice);
}

static void test_follow_silence(void)
{
    static const char reject[] =
        "{\"v\":1,\"id\":\"r\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.reject\",\"payload\":{\"reason\":\"busy\"}}";
    static const char empty[] =
        "{\"v\":1,\"id\":\"t\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.transcript\",\"payload\":{\"stream_id\":9,"
        "\"text\":\"\",\"final\":true}}";
    for (int mode = 0; mode < 2; ++mode) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        nova_voice_follow_up(voice, 1);
        finish_follow_reply(voice);
        fake_ticks += 300;
        nova_voice_tick(voice);
        if (mode == 0) {
            overlap_message(voice, reject);
        } else {
            overlap_message(voice, overlap_accept);
            nova_voice_end(voice, 1);
            overlap_message(voice, empty);
            fake_ticks += 3000;
            nova_voice_tick(voice);
        }
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        assert(nova_voice_status(voice)->follow_up == 0);
        nova_voice_free(voice);
    }
}

static void test_external_start_no_effect(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    nova_voice_mute(voice, 1);
    nova_voice_info before = *nova_voice_status(voice);
    int changes = changed_count;
    unsigned sends = fixture.sends;
    assert(nova_voice_start(voice) == 0);
    assert(memcmp(&before, nova_voice_status(voice), sizeof(before)) == 0);
    assert(changed_count == changes);
    assert(fixture.sends == sends);
    nova_voice_mute(voice, 0);
    assert(nova_voice_start(voice) == 1);
    before = *nova_voice_status(voice);
    changes = changed_count;
    sends = fixture.sends;
    assert(nova_voice_start(voice) == 0);
    assert(memcmp(&before, nova_voice_status(voice), sizeof(before)) == 0);
    assert(changed_count == changes);
    assert(fixture.sends == sends);
    nova_voice_free(voice);
}

static void test_mute_during_work(void)
{
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_open_turn(&fixture);
    nova_voice_mute(voice, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
    overlap_message(voice, follow_speak);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    assert(fixture.stops == 0);
    nova_voice_press(voice);
    assert(fixture.stops == 1);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(fixture.mic == 0);
    nova_voice_free(voice);

    speaker_fixture speaking = {0};
    voice = overlap_open_turn(&speaking);
    overlap_message(voice, follow_speak);
    int before = changed_count;
    nova_voice_mute(voice, 1);
    assert(changed_count > before);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_SPEAKING);
    assert(speaking.stops == 0);
    nova_voice_free(voice);

    speaker_fixture pending = {0};
    voice = overlap_connected(&pending);
    overlap_message(voice, overlap_notice);
    nova_voice_press(voice);
    nova_voice_mute(voice, 1);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(pending.mic == 0);
    nova_voice_mute(voice, 0);
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_free(voice);
}

static void test_follow_no_speech_or_failure(void)
{
    static const char cancelled[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.end\",\"payload\":{\"stream_id\":22,"
        "\"reason\":\"cancelled\"}}";
    static const char error[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":\"voice-9\","
        "\"type\":\"error\",\"payload\":{\"code\":\"internal\",\"message\":\"x\","
        "\"ref\":\"voice-9\"}}";
    static const char other_turn[] =
        "{\"v\":1,\"id\":\"s\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.speak.start\",\"payload\":{\"turn_id\":43,"
        "\"stream_id\":22,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"other\"}}";
    static const uint8_t frame[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    for (int mode = 0; mode < 8; ++mode) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_open_turn(&fixture);
        nova_voice_follow_up(voice, 1);
        if (mode == 0) {
            overlap_message(voice, overlap_notice);
            overlap_message(voice, overlap_notice_end);
            nova_voice_played(voice, 22, 1);
        } else if (mode == 1) {
            overlap_message(voice, follow_queued);
            overlap_message(voice, follow_speak);
            overlap_message(voice, follow_final);
            overlap_message(voice, overlap_notice_end);
            nova_voice_played(voice, 22, 1);
        } else if (mode == 2) {
            overlap_message(voice, follow_queued);
            overlap_message(voice, follow_speak);
            nova_voice_played(voice, 22, 0);
        } else if (mode == 3) {
            overlap_message(voice, follow_queued);
            overlap_message(voice, follow_final);
            fake_ticks += 10000;
            nova_voice_tick(voice);
        } else if (mode == 4) {
            overlap_message(voice, follow_queued);
            overlap_message(voice, follow_speak);
            overlap_message(voice, cancelled);
        } else if (mode == 5) {
            overlap_message(voice, error);
        } else if (mode == 6) {
            fake_ticks += 60000;
            nova_voice_tick(voice);
        } else {
            overlap_message(voice, follow_queued);
            overlap_message(voice, other_turn);
            nova_voice_message(voice, 2, frame, sizeof(frame));
            overlap_message(voice, follow_final);
            overlap_message(voice, overlap_notice_end);
            nova_voice_played(voice, 22, 1);
        }
        fake_ticks += 500;
        nova_voice_tick(voice);
        assert(nova_voice_status(voice)->state != NOVA_VOICE_LISTENING);
        assert(fixture.mic == 0);
        nova_voice_free(voice);
    }
}

static void test_random_follow_mute(void)
{
    static const uint8_t frame[] = {1, 1, 0, 0, 0, 22, 0, 0, 0, 0, 1, 0};
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    fixture.track_streams = 1;
    uint32_t random = 0x19a45b31u;
    for (unsigned i = 0; i < 200000; ++i) {
        random = random * 1664525u + 1013904223u;
        fixture.events_len = 0;
        fake_ticks += (random >> 16) % 400;
        switch ((random >> 24) % 20) {
        case 0: nova_voice_press(voice); break;
        case 1: (void)nova_voice_start(voice); break;
        case 2: nova_voice_mute(voice, 1); break;
        case 3: nova_voice_mute(voice, 0); break;
        case 4: nova_voice_follow_up(voice, 1); break;
        case 5: nova_voice_follow_up(voice, 0); break;
        case 6:
            if (fixture.server_wait && !fixture.server_open) {
                fixture.server_wait = 0;
                fixture.server_open = 1;
                overlap_message(voice, overlap_accept);
            }
            break;
        case 7: overlap_message(voice, follow_speak); break;
        case 8: overlap_message(voice, overlap_notice_end); break;
        case 9: nova_voice_played(voice, 22, 1); break;
        case 10: nova_voice_end(voice, 1); break;
        case 11: nova_voice_end(voice, 0); break;
        case 12:
            nova_voice_connected(voice, 0);
            fixture.server_wait = 0;
            fixture.server_open = 0;
            break;
        case 13:
            nova_voice_connected(voice, 1);
            fixture.server_wait = 0;
            fixture.server_open = 0;
            break;
        case 14: overlap_message(voice, follow_queued); break;
        case 15: overlap_message(voice, follow_final); break;
        case 16: nova_voice_message(voice, 2, frame, sizeof(frame)); break;
        case 17: nova_voice_played(voice, 22, 0); break;
        case 18: overlap_message(voice, overlap_notice); break;
        default: nova_voice_tick(voice); break;
        }
        const nova_voice_info *info = nova_voice_status(voice);
        assert(!info->muted || !fixture.mic);
        assert(!fixture.mic || info->state == NOVA_VOICE_LISTENING);
        assert(!fixture.mic || fixture.server_open);
    }
    nova_voice_follow_up(voice, 0);
    nova_voice_mute(voice, 1);
    for (int i = 0; i < 4; ++i) {
        fake_ticks += 200000;
        fixture.events_len = 0;
        nova_voice_tick(voice);
    }
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE ||
        nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
    assert(fixture.mic == 0);
    nova_voice_free(voice);
}

static void test_wake_listen(void)
{
    static const char cancelled[] =
        "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.end\",\"payload\":{\"stream_id\":9,"
        "\"reason\":\"cancelled\"}}";
    for (int thinking = 0; thinking < 2; thinking++) {
        speaker_fixture fixture = {0};
        nova_voice *voice = overlap_connected(&fixture);
        nova_voice_follow_up(voice, 1);
        assert(nova_voice_start_wake(voice) == 1);
        nova_voice_tick(voice);
        assert(fixture.start_wake);
        overlap_message(voice, overlap_accept);
        assert(fixture.mic && fixture.mic_wake);
        if (thinking) {
            nova_voice_end(voice, 1);
            assert(nova_voice_status(voice)->state == NOVA_VOICE_THINKING);
        }
        overlap_message(voice, cancelled);
        assert(!fixture.mic);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        assert(!nova_voice_follow_waiting(voice));
        fake_ticks += 1000;
        nova_voice_tick(voice);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_start(voice) == 1);
        nova_voice_tick(voice);
        assert(!fixture.start_wake);
        overlap_message(voice, overlap_accept);
        assert(!fixture.mic_wake);
        nova_voice_end(voice, 1);
        overlap_message(voice, cancelled);
        assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
        assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
        nova_voice_free(voice);
    }
    speaker_fixture fixture = {0};
    nova_voice *voice = overlap_connected(&fixture);
    static const char reject[] =
        "{\"v\":1,\"id\":\"r\",\"node\":\"core\",\"ref\":null,"
        "\"type\":\"control.listen.reject\",\"payload\":{\"reason\":\"busy\"}}";
    assert(nova_voice_start_wake(voice) == 1);
    nova_voice_tick(voice);
    overlap_message(voice, reject);
    nova_voice_press(voice);
    overlap_message(voice, overlap_accept);
    assert(fixture.mic && !fixture.mic_wake);
    nova_voice_connected(voice, 0);
    nova_voice_connected(voice, 1);
    nova_voice_press(voice);
    assert(!fixture.start_wake);
    overlap_message(voice, overlap_accept);
    assert(!fixture.mic_wake);
    nova_voice_end(voice, 1);
    overlap_message(voice, cancelled);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_free(voice);

    speaker_fixture follow = {0};
    voice = overlap_connected(&follow);
    nova_voice_follow_up(voice, 1);
    assert(nova_voice_start_wake(voice) == 1);
    nova_voice_tick(voice);
    assert(follow.start_wake);
    overlap_message(voice, overlap_accept);
    nova_voice_end(voice, 1);
    finish_follow_reply(voice);
    assert(nova_voice_follow_waiting(voice));
    follow.start_wake = 1;
    fake_ticks += 300;
    nova_voice_tick(voice);
    assert(nova_voice_status(voice)->follow_up);
    assert(!follow.start_wake);
    overlap_message(voice, overlap_accept);
    assert(!follow.mic_wake);
    nova_voice_free(voice);
}

int main(void)
{
    test_wake_listen();
    test_external_start_no_effect();
    test_mute_during_work();
    test_follow_no_speech_or_failure();
    test_follow_limit();
    test_follow_wait_cancel();
    test_follow_press_cancellation();
    test_follow_final_after_playback();
    test_follow_silence();
    test_random_follow_mute();
    test_follow_boundary();
    test_external_start_send_failure();
    test_mute_and_external_start();
    test_mute_late_accept_and_speech();
    assert(nova_voice_new(NULL) == NULL);
    int sends = 0;
    nova_voice_config config = {0};
    config.play_start = noop_play_start;
    config.play = noop_play;
    config.play_end = noop_play_control;
    config.play_stop = noop_play_control;
    config.mic = noop_mic;
    config.changed = noop_changed;
    config.ctx = &sends;
    config.node = "test";
    config.send = send_message;
    config.now = clock_now;
    config.ticks_ms = clock_now;
    config.random = random_bytes;
    nova_voice *voice = nova_voice_new(&config);
    assert(voice != NULL);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
    nova_voice_connected(voice, 0);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_NONE);
    nova_voice_press(voice);
    assert(sends == 0);
    nova_voice_connected(voice, 1);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_IDLE);
    nova_voice_press(voice);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_LISTENING);
    assert(sends == 1);
    nova_voice_connected(voice, 0);
    assert(nova_voice_status(voice)->state == NOVA_VOICE_OFFLINE);
    assert(nova_voice_status(voice)->reason == NOVA_VOICE_REASON_CONNECTION_LOST);
    nova_voice_free(voice);
    test_cancel_while_waiting();
    test_accept();
    test_frames();
    test_recording_cancel();
    test_voice_set();
    test_listen_limit();
    test_recording_timeout();
    test_empty_transcript_timeout();
    test_accept_timeout();
    test_cancelled_accept_timeout();
    test_turn_final();
    test_reject();
    test_changed_once();
    test_late_accept_cancelled();
    test_reject_after_cancel_restarts();
    test_tick_random_retry();
    test_turn_error();
    test_send_errors();
    test_disconnect_phases();
    test_last_frame_boundaries();
    test_transcript_utf8_boundary();
    test_other_stream_ignored();
    test_required_callbacks();
    test_cancel_random_retry();
    test_start_error();
    test_error_after_wait_cancel();
    test_speak_start();
    test_unsupported_speak();
    test_speak_frames();
    test_speak_drain_done();
    test_speak_interrupted();
    test_chained_speak(0);
    test_chained_speak(1);
    test_speak_interrupt();
    test_speak_player_failure();
    test_speak_timeouts();
    test_text_while_speaking();
    test_speak_disconnect();
    test_speak_during_listening();
    test_dismissed_turn_speak();
    test_speak_end_before_last();
    test_cancel_chained_speak();
    test_bad_speak_frames();
    test_old_drain_timeout();
    test_player_failure_after_end_and_unknown();
    test_interrupt_after_speak_end();
    test_three_chained_streams();
    test_all_pending_slots_retry();
    test_newest_cancel_slots();
    test_speaking_send_failure();
    test_cancelled_wait_with_notice();
    test_multiple_speaking_presses();
    test_completed_transcript_notice_returns_idle();
    test_notice_turn_identity_and_late_speech();
    test_notice_preserves_open_turn();
    test_notice_resume_after_interruption();
    test_notice_turn_deadlines();
    test_listen_error_during_notice();
    test_unowned_speech_returns_idle();
    test_turn_failure_during_speech();
    test_notice_cancel_after_turn_error();
    test_failed_speech_closes_turn();
    test_notice_after_listen_limit();
    test_own_speech_interruption_closes_turn();
    test_notice_preserves_transcript_deadline();
    test_cancelled_listen_closes_turn();
    return 0;
}