#include "nova/link.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void *__real_calloc(size_t count, size_t size) __attribute__((weak));

static int fail_calloc;

void *__wrap_calloc(size_t count, size_t size)
{
    if (fail_calloc) {
        fail_calloc = 0;
        return NULL;
    }
    return __real_calloc ? __real_calloc(count, size) : calloc(count, size);
}

typedef struct {
    uint64_t ticks;
    int64_t now;
    int clock_valid;
    int have_credentials;
    int credential_calls;
    int releases;
    int opens;
    int socket_ok;
    int session_opens;
    int session_error;
    int poll_error;
    int http_status;
    int closes;
    int sends;
    uint64_t activity;
    const char *event;
    char sent[1024];
    nova_link *link;
    int callback_send_result;
    int callbacks;
    int idles;
    uint32_t idle_ms;
    uint32_t step_cost;
    uint32_t sync_cost;
    int pending_once;
    int out_pending;
    int random_max;
    int clock_calls;
    int credential_successes;
    int send_error;
    nova_ws_type event_type;
    int event_skipped;
    int frees;
} fake;

nova_session *nova_session_open(const nova_session_config *cfg, const nova_session_io *io,
    int *error)
{
    fake *f = io->io;
    (void)cfg;
    f->session_opens++;
    *error = f->session_error;
    if (cfg->http_error) {
        cfg->http_error->status = f->http_status;
    }
    return *error ? NULL : (nova_session *)f;
}

void nova_session_free(nova_session *s) { ((fake *)s)->frees++; }
int nova_session_send_start(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    fake *f = (fake *)s;
    if (f->send_error) {
        return f->send_error;
    }
    assert(type == NOVA_WS_TEXT && len < sizeof(f->sent));
    memcpy(f->sent, data, len);
    f->sent[len] = '\0';
    f->sends++;
    f->out_pending = 1;
    return 0;
}
int nova_session_send_step(nova_session *s, uint32_t max_ms)
{
    fake *f = (fake *)s;
    if (f->pending_once) {
        f->pending_once = 0;
        return 0;
    }
    if (f->step_cost > max_ms) {
        f->ticks += max_ms;
        return 0;
    }
    f->ticks += f->step_cost;
    f->out_pending = 0;
    return 1;
}
int nova_session_poll(nova_session *s, uint32_t max_ms, nova_ws_message *message)
{
    fake *f = (fake *)s;
    if (f->out_pending) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (f->poll_error) {
        return f->poll_error;
    }
    if (f->event) {
        message->type = f->event_type ? f->event_type : NOVA_WS_TEXT;
        message->data = (const uint8_t *)f->event;
        message->len = strlen(f->event);
        message->skipped = f->event_skipped;
        f->event_skipped = 0;
        f->event_type = 0;
        f->event = NULL;
        f->activity++;
        return 1;
    }
    f->ticks += max_ms;
    return 0;
}
uint64_t nova_session_activity(const nova_session *s) { return ((const fake *)s)->activity; }
int nova_session_send(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    ((fake *)s)->ticks += ((fake *)s)->sync_cost;
    return nova_session_send_start(s, type, data, len);
}

static int credentials(void *ctx, nova_link_credentials *out)
{
    fake *f = ctx;
    f->credential_calls++;
    if (!f->have_credentials) {
        return -1;
    }
    f->credential_successes++;
    memset(out, 0, sizeof(*out));
    out->node_id = "test";
    out->session.host = "localhost";
    out->not_before = 100;
    out->not_after = 200;
    return 0;
}

static void release_credentials(void *ctx, nova_link_credentials *credentials)
{
    ((fake *)ctx)->releases++;
    memset(credentials, 0, sizeof(*credentials));
}

static int open_socket(void *ctx, const char *host, uint32_t timeout, nova_session_io *io)
{
    fake *f = ctx;
    (void)host;
    (void)timeout;
    f->opens++;
    io->io = f;
    return f->socket_ok ? 0 : -1;
}

static void close_socket(void *ctx, nova_session_io *io)
{
    (void)io;
    ((fake *)ctx)->closes++;
}
static int clock_valid(void *ctx)
{
    fake *f = ctx;
    f->clock_calls++;
    return f->clock_valid;
}
static int64_t now(void *ctx) { return ((fake *)ctx)->now; }
static uint64_t ticks(void *ctx) { return ((fake *)ctx)->ticks; }
static int random_bytes(void *ctx, uint8_t *out, size_t len)
{
    fake *f = ctx;
    memset(out, f->random_max ? 0xff : 0, len);
    return 0;
}

static void idle(void *ctx, uint32_t ms)
{
    fake *f = ctx;
    f->idles++;
    f->idle_ms = ms;
    f->ticks += ms;
}

static void message_callback(void *ctx, nova_ws_type type, const uint8_t *data, size_t len)
{
    fake *f = ctx;
    (void)type;
    (void)data;
    (void)len;
    f->callbacks++;
    f->callback_send_result = nova_link_send(f->link, NOVA_WS_TEXT, (const uint8_t *)"x", 1);
}

static void test_refusal_retry(void)
{
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1,
        .session_error = NOVA_SESSION_HTTP, .http_status = 403};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket, clock_valid, now, ticks,
        random_bytes, idle, NULL, &f};
    nova_link *link = nova_link_new(&cfg);
    nova_link_reason reason;
    uint32_t remaining;
    assert(link);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_REFUSED && remaining == 500 && f.closes == 1);
    assert(nova_link_step(link, 0) == 0 && f.session_opens == 1);
    f.session_error = 0;
    f.ticks += 500;
    assert(nova_link_step(link, 0) == 0 && f.session_opens == 2);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTING);
    nova_link_free(link);
    assert(f.closes == 2);
}

static void test_successful_reply_resets_backoff(int network_loss)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"type\":\"hello_ack\","
        "\"ref\":null,\"payload\":{\"accepted_version\":1,\"accepted_minor\":13,"
        "\"heartbeat_interval_secs\":15,\"server_time_ms\":0}}";
    static const char request[] = "{\"v\":1,\"id\":\"req1\",\"node\":\"test\","
        "\"type\":\"control.attention.list\",\"ref\":null,\"payload\":{}}";
    static const char reply[] = "{\"v\":1,\"id\":\"b\",\"node\":\"core\","
        "\"type\":\"control.attention.list.result\",\"ref\":\"other\",\"payload\":{}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket, clock_valid, now, ticks,
        random_bytes, idle, NULL, &f};
    nova_link *link = nova_link_new(&cfg);
    nova_link_reason reason;
    uint32_t remaining;
    assert(link);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(remaining == 500);
    f.ticks += 500;
    f.socket_ok = 1;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    assert(nova_link_accepted_minor(link) == 13);
    assert(nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)request, strlen(request)) == 0);
    f.event = reply;
    assert(nova_link_step(link, 0) == 0);
    nova_link_reply_ok(link);
    if (network_loss) {
        nova_link_set_network(link, 0);
        assert(nova_link_step(link, 0) == 0);
        assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NETWORK_DOWN);
        assert(nova_link_accepted_minor(link) == 0);
        f.socket_ok = 0;
        nova_link_set_network(link, 1);
    } else {
        f.poll_error = NOVA_SESSION_CLOSED;
    }
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(reason == (network_loss ? NOVA_LINK_REASON_UNREACHABLE : NOVA_LINK_REASON_CLOSED));
    assert(remaining == 500);
    nova_link_free(link);
}

static void test_send_deadline(void)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"type\":\"hello_ack\","
        "\"ref\":null,\"payload\":{\"accepted_version\":1,\"accepted_minor\":13,"
        "\"heartbeat_interval_secs\":1,\"server_time_ms\":0}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket,
        clock_valid, now, ticks, random_bytes, idle, NULL, &f};
    nova_link *link = nova_link_new(&cfg);
    assert(link);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    f.ticks += 1000;
    f.pending_once = 1;
    assert(nova_link_step(link, 0) == 0);
    f.step_cost = 4000;
    f.sync_cost = 4000;
    uint64_t start = f.ticks;
    assert(nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)"x", 1) < 0);
    assert(f.ticks - start == 5000);
    nova_link_reason reason;
    assert(nova_link_status(link, &reason, NULL, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_TIMEOUT && f.closes == 1);
    nova_link_free(link);
}

static void test_pending_heartbeat_silence(void)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"type\":\"hello_ack\","
        "\"ref\":null,\"payload\":{\"accepted_version\":1,\"accepted_minor\":13,"
        "\"heartbeat_interval_secs\":1,\"server_time_ms\":0}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket,
        clock_valid, now, ticks, random_bytes, idle, NULL, &f};
    nova_link *link = nova_link_new(&cfg);
    assert(link);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    f.ticks += 1000;
    f.pending_once = 1;
    assert(nova_link_step(link, 0) == 0);
    f.ticks += 2000;
    f.pending_once = 1;
    f.event = "{\"v\":1,\"id\":\"h\",\"node\":\"core\",\"type\":\"heartbeat\","
        "\"ref\":null,\"payload\":{\"timestamp_ms\":0}}";
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    nova_link_free(link);
}

static void test_hello(void)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\",\"type\":\"hello_ack\","
        "\"ref\":null,\"payload\":{\"accepted_version\":1,\"accepted_minor\":16,"
        "\"heartbeat_interval_secs\":1,\"server_time_ms\":0}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket, clock_valid, now, ticks,
        random_bytes, idle, NULL, &f};
    cfg.message = message_callback;
    nova_link *link = nova_link_new(&cfg);
    assert(link);
    f.link = link;
    assert(nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)"x", 1) < 0);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTING);
    assert(f.session_opens == 1);
    assert(f.credential_calls == 1 && f.releases == 1);
    assert(nova_link_step(link, 0) == 0);
    assert(f.sends == 1 && strstr(f.sent, "\"type\":\"hello\""));
    assert(strstr(f.sent, "\"protocol_minor\":16"));
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    assert(nova_link_accepted_minor(link) == 16);
    f.clock_valid = 0;
    f.have_credentials = 0;
    f.now = 300;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    f.clock_valid = 1;
    f.have_credentials = 1;
    f.event = "{\"v\":1,\"id\":\"e\",\"node\":\"core\",\"type\":\"error\","
        "\"ref\":null,\"payload\":{\"code\":\"test\",\"message\":\"test\"}}";
    assert(nova_link_step(link, 0) == 0);
    assert(f.callbacks == 1 && f.callback_send_result < 0);
    assert(nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)"x", 1) == 0);
    assert(f.sends == 2 && !strcmp(f.sent, "x"));
    f.now = 180;
    f.ticks += 2500;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    assert(f.sends == 3 && strstr(f.sent, "\"type\":\"heartbeat\""));
    f.now = 120;
    f.ticks += 500;
    f.event = "{\"v\":1,\"id\":\"h\",\"node\":\"core\",\"type\":\"heartbeat\","
        "\"ref\":null,\"payload\":{\"timestamp_ms\":0}}";
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    f.ticks += 3000;
    assert(nova_link_step(link, 0) == 0);
    nova_link_reason reason;
    uint32_t remaining;
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_SILENT && remaining == 500 && f.closes == 1);
    nova_link_free(link);
    assert(f.closes == 1);
}


static nova_link *make_link(fake *f)
{
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket,
        clock_valid, now, ticks, random_bytes, idle, message_callback, f};
    nova_link *link = nova_link_new(&cfg);
    f->link = link;
    return link;
}

static void test_delays(int maximum)
{
    static const uint32_t base[] = {1000, 2000, 4000, 8000, 16000, 32000,
        60000, 60000, 60000};
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .random_max = maximum};
    nova_link *link = make_link(&f);
    assert(link);
    nova_link_set_network(link, 1);
    for (size_t i = 0; i < sizeof(base) / sizeof(base[0]); i++) {
        uint32_t remaining;
        nova_link_reason reason;
        assert(nova_link_step(link, 0) == 0);
        assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
        assert(reason == NOVA_LINK_REASON_UNREACHABLE);
        assert(remaining == (maximum ? base[i] : base[i] / 2));
        assert(f.opens == (int)i + 1);
        assert(f.releases == f.credential_successes);
        f.ticks += remaining;
    }
    nova_link_free(link);
}

static void test_local_states(void)
{
    fake f = {.now = 150};
    nova_link *link = make_link(&f);
    assert(link);
    nova_link_stop(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_STOPPED);
    f.ticks += 1000;
    assert(nova_link_step(link, 0) == 0);
    assert(f.clock_calls == 0 && f.credential_calls == 0);
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NETWORK_DOWN);
    f.ticks += 1000;
    assert(nova_link_step(link, 0) == 0);
    assert(f.clock_calls == 0 && f.credential_calls == 0);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NO_CLOCK);
    assert(f.clock_calls == 1 && f.credential_calls == 0);
    f.clock_valid = 1;
    f.ticks += 999;
    assert(nova_link_step(link, 0) == 0);
    assert(f.clock_calls == 1 && f.credential_calls == 0);
    f.ticks++;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NO_CREDENTIALS);
    assert(f.clock_calls == 2 && f.credential_calls == 1);
    f.have_credentials = 1;
    f.now = 99;
    f.ticks += 999;
    assert(nova_link_step(link, 0) == 0);
    assert(f.credential_calls == 1);
    f.ticks++;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CERT_NOT_YET_VALID);
    assert(f.releases == 1 && f.credential_successes == 1);
    f.now = 201;
    f.ticks += 999;
    assert(nova_link_step(link, 0) == 0);
    assert(f.credential_calls == 2 && f.releases == 1);
    f.ticks++;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CERT_EXPIRED);
    assert(f.credential_calls == 3 && f.releases == 2);
    f.now = 150;
    f.ticks += 999;
    assert(nova_link_step(link, 0) == 0);
    assert(f.credential_calls == 3 && f.releases == 2);
    f.ticks++;
    assert(nova_link_step(link, 0) == 0);
    uint32_t delay;
    assert(nova_link_status(link, NULL, &delay, NULL) == NOVA_LINK_WAITING);
    assert(delay == 500 && f.opens == 1);
    assert(f.releases == f.credential_successes);
    nova_link_free(link);
}

static void test_resources(void)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\","
        "\"type\":\"hello_ack\",\"ref\":null,\"payload\":{\"accepted_version\":1,"
        "\"accepted_minor\":13,\"heartbeat_interval_secs\":15,\"server_time_ms\":0}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1};
#ifdef NOVA_LINK_TEST_ALLOC
    assert(__real_calloc);
#endif
    if (__real_calloc) {
        fail_calloc = 1;
        assert(make_link(&f) == NULL);
        assert(!fail_calloc && f.opens == 0 && f.releases == 0);
    }
    nova_link *link = make_link(&f);
    assert(link);
    nova_link_set_network(link, 1);
    f.session_error = NOVA_SESSION_RESOURCE;
    assert(nova_link_step(link, 0) == 0);
    nova_link_reason reason;
    uint32_t delay;
    assert(nova_link_status(link, &reason, &delay, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_RESOURCE && delay == 500 && f.closes == 1);
    assert(f.releases == f.credential_successes);
    f.session_error = 0;
    f.ticks += delay;
    assert(nova_link_step(link, 0) == 0);
    f.send_error = NOVA_SESSION_RESOURCE;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, &reason, &delay, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_RESOURCE && delay == 1000 && f.closes == 2);
    assert(f.frees == 1 && f.releases == f.credential_successes);
    f.send_error = 0;
    f.ticks += delay;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    nova_link_free(link);
    assert(f.closes == 3 && f.frees == 2 && f.releases == f.credential_successes);
}

static void test_incoming(void)
{
    static const char ack[] = "{\"v\":1,\"id\":\"a\",\"node\":\"core\","
        "\"type\":\"hello_ack\",\"ref\":null,\"payload\":{\"accepted_version\":1,"
        "\"accepted_minor\":13,\"heartbeat_interval_secs\":15,\"server_time_ms\":0}}";
    static const char error[] = "{\"v\":1,\"id\":\"e\",\"node\":\"core\","
        "\"type\":\"error\",\"ref\":null,\"payload\":{\"code\":\"denied\","
        "\"message\":\"denied\"}}";
    fake f = {.now = 150, .clock_valid = 1, .have_credentials = 1, .socket_ok = 1};
    nova_link *link = make_link(&f);
    assert(link);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.ticks = 4000;
    f.event = "binary";
    f.event_type = NOVA_WS_BINARY;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTING);
    f.ticks = 9999;
    f.event = "{bad";
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTING);
    assert(f.callbacks == 0);
    f.ticks = 10000;
    assert(nova_link_step(link, 0) == 0);
    nova_link_reason reason;
    assert(nova_link_status(link, &reason, NULL, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_TIMEOUT && f.closes == 1);
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = error;
    assert(nova_link_step(link, 0) == 0);
    const char *core_reason;
    assert(nova_link_status(link, &reason, NULL, &core_reason) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_CORE && core_reason && !strcmp(core_reason, "denied"));
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_step(link, 0) == 0);
    f.event = ack;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    f.event = "{bad";
    assert(nova_link_step(link, 0) == 0);
    f.event = error;
    f.event_skipped = 1;
    assert(nova_link_step(link, 0) == 0);
    assert(f.callbacks == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CONNECTED);
    nova_link_free(link);
}

int main(void)
{
    fake f = {0};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket, clock_valid, now, ticks,
        random_bytes, idle, NULL, &f};
    nova_link *link = nova_link_new(&cfg);
    assert(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NETWORK_DOWN);
    assert(f.opens == 0);
    assert(nova_link_step(link, 100) == 0);
    assert(f.idles == 1 && f.idle_ms == 100);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NO_CLOCK);
    f.clock_valid = 1;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NO_CLOCK);
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NO_CREDENTIALS);
    f.have_credentials = 1;
    f.now = 99;
    f.ticks += 1000;
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CERT_NOT_YET_VALID);
    f.now = 201;
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_CERT_EXPIRED);
    assert(f.opens == 0);
    nova_link_stop(link);
    assert(nova_link_step(link, 0) == 0);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_STOPPED);
    f.now = 150;
    nova_link_retry(link);
    assert(nova_link_step(link, 0) == 0);
    nova_link_reason reason;
    uint32_t remaining;
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(reason == NOVA_LINK_REASON_UNREACHABLE && remaining == 500 && f.opens == 1);
    f.ticks += 499;
    assert(nova_link_step(link, 0) == 0 && f.opens == 1);
    f.ticks++;
    assert(nova_link_step(link, 0) == 0 && f.opens == 2);
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(remaining == 1000);
    nova_link_set_network(link, 0);
    f.ticks += 3000;
    assert(nova_link_step(link, 0) == 0 && f.opens == 2);
    assert(nova_link_status(link, NULL, NULL, NULL) == NOVA_LINK_NETWORK_DOWN);
    nova_link_set_network(link, 1);
    assert(nova_link_step(link, 0) == 0 && f.opens == 3);
    assert(nova_link_status(link, &reason, &remaining, NULL) == NOVA_LINK_WAITING);
    assert(remaining == 2000);
    nova_link_free(link);
    test_hello();
    test_send_deadline();
    test_pending_heartbeat_silence();
    test_refusal_retry();
    test_successful_reply_resets_backoff(0);
    test_successful_reply_resets_backoff(1);
    test_delays(0);
    test_delays(1);
    test_local_states();
    test_resources();
    test_incoming();
    puts("link local-state tests passed");
    return 0;
}
