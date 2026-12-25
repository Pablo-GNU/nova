#include "nova/voice.h"
#include <assert.h>
#include <stdint.h>
#include <string.h>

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
    nova_voice_message(voice, 1, (const uint8_t *)delta1, strlen(delta1));
    nova_voice_message(voice, 1, (const uint8_t *)delta2, strlen(delta2));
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

static void test_accept_timeout(void)
{
    audio_fixture fixture = {0};
    nova_voice_config config = {0};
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

int main(void)
{
    assert(nova_voice_new(NULL) == NULL);
    int sends = 0;
    nova_voice_config config = {0};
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
    return 0;
}
