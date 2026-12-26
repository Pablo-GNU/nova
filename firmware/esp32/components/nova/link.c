#include "nova/link.h"
#include "nova/parse.h"
#include "nova/proto.h"
#include <stdlib.h>
#include <string.h>

#define LINK_DIAL_MS 30000u
#define LINK_HELLO_MS 10000u
#define LINK_WRITE_MS 5000u
#define LINK_MINOR 16

enum {
    PHASE_IDLE, PHASE_HELLO_START, PHASE_HELLO_SEND, PHASE_HELLO_WAIT, PHASE_READY,
    PHASE_HEART_SEND
};

struct nova_link {
    nova_link_config cfg;
    nova_link_state state;
    int network;
    int stopped;
    int in_callback;
    int retry_pending;
    int check_pending;
    uint64_t check_start;
    uint32_t attempt;
    uint32_t delay_ms;
    uint64_t retry_start;
    nova_link_reason reason;
    nova_session *session;
    nova_session_io io;
    int socket_live;
    int phase;
    char node[NOVA_ID_SIZE];
    char core_reason[NOVA_ID_SIZE];
    uint64_t dial_start;
    uint64_t hello_start;
    uint64_t accepted_minor;
    uint64_t connected_at;
    uint64_t last_activity;
    uint64_t seen_activity;
    uint64_t heartbeat_at;
    uint32_t heartbeat_ms;
    int successful_reply;
};

nova_link *nova_link_new(const nova_link_config *cfg)
{
    if (!cfg || !cfg->credentials || !cfg->release || !cfg->open || !cfg->close ||
        !cfg->clock_valid ||
        !cfg->now || !cfg->ticks_ms || !cfg->random || !cfg->idle) {
        return NULL;
    }
    nova_link *link = calloc(1, sizeof(*link));
    if (link) {
        link->cfg = *cfg;
        link->state = NOVA_LINK_NETWORK_DOWN;
    }
    return link;
}

static void disconnect(nova_link *link)
{
    if (link->session) {
        nova_session_free(link->session);
        link->session = NULL;
    }
    if (link->socket_live) {
        link->cfg.close(link->cfg.ctx, &link->io);
        link->socket_live = 0;
    }
    memset(&link->io, 0, sizeof(link->io));
    link->phase = PHASE_IDLE;
}

void nova_link_free(nova_link *link)
{
    if (link) {
        disconnect(link);
        free(link);
    }
}

void nova_link_set_network(nova_link *link, int up)
{
    if (link) {
        if (up && !link->network) {
            link->retry_pending = 0;
            link->check_pending = 0;
        }
        link->network = !!up;
    }
}

void nova_link_stop(nova_link *link)
{
    if (link) {
        link->stopped = 1;
    }
}

void nova_link_retry(nova_link *link)
{
    if (link) {
        link->stopped = 0;
        link->retry_pending = 0;
        link->check_pending = 0;
    }
}

void nova_link_reply_ok(nova_link *link)
{
    if (link && link->state == NOVA_LINK_CONNECTED) {
        link->successful_reply = 1;
    }
}

uint64_t nova_link_accepted_minor(const nova_link *link)
{
    return link && link->state == NOVA_LINK_CONNECTED ? link->accepted_minor : 0;
}

nova_link_state nova_link_status(const nova_link *link, nova_link_reason *reason,
    uint32_t *retry_ms, const char **core_reason)
{
    if (reason) {
        *reason = link ? link->reason : NOVA_LINK_REASON_NONE;
    }
    if (retry_ms) {
        *retry_ms = 0;
        if (link && link->state == NOVA_LINK_WAITING) {
            uint64_t elapsed = link->cfg.ticks_ms(link->cfg.ctx) - link->retry_start;
            if (elapsed < link->delay_ms) {
                *retry_ms = link->delay_ms - (uint32_t)elapsed;
            }
        }
    }
    if (core_reason) {
        *core_reason = link && link->core_reason[0] ? link->core_reason : NULL;
    }
    return link ? link->state : NOVA_LINK_STOPPED;
}

static void retry_later(nova_link *link, nova_link_reason reason)
{
    uint8_t bytes[4];
    uint32_t n = 0;
    uint32_t base = 1000;
    unsigned shift = link->attempt < 6 ? link->attempt : 6;
    base <<= shift;
    if (base > 60000) {
        base = 60000;
    }
    if (!link->cfg.random(link->cfg.ctx, bytes, sizeof(bytes))) {
        n = (uint32_t)bytes[0] << 24 | (uint32_t)bytes[1] << 16 |
            (uint32_t)bytes[2] << 8 | bytes[3];
    }
    link->delay_ms = base / 2 + (uint32_t)((uint64_t)(base / 2) * n / UINT32_MAX);
    if (link->attempt != UINT32_MAX) {
        link->attempt++;
    }
    link->reason = reason;
    if (reason != NOVA_LINK_REASON_CORE) {
        link->core_reason[0] = '\0';
    }
    link->retry_start = link->cfg.ticks_ms(link->cfg.ctx);
    link->retry_pending = 1;
    link->state = NOVA_LINK_WAITING;
}

static nova_link_reason session_reason(int error, const nova_session_http_error *http)
{
    if (error == NOVA_SESSION_TIMEOUT) {
        return NOVA_LINK_REASON_TIMEOUT;
    }
    if (error == NOVA_SESSION_TRANSPORT) {
        return NOVA_LINK_REASON_NETWORK;
    }
    if (error == NOVA_SESSION_IDENTITY) {
        return NOVA_LINK_REASON_IDENTITY;
    }
    if (error == NOVA_SESSION_HTTP && (http->status == 401 || http->status == 403)) {
        return NOVA_LINK_REASON_REFUSED;
    }
    if (error == NOVA_SESSION_CLOSED) {
        return NOVA_LINK_REASON_CLOSED;
    }
    if (error == NOVA_SESSION_RESOURCE) {
        return NOVA_LINK_REASON_RESOURCE;
    }
    return NOVA_LINK_REASON_TLS;
}

static void reset_if_useful(nova_link *link)
{
    if ((link->phase == PHASE_READY || link->phase == PHASE_HEART_SEND) &&
        (link->successful_reply ||
         link->cfg.ticks_ms(link->cfg.ctx) - link->connected_at >= 30000)) {
        link->attempt = 0;
    }
}

static void failed(nova_link *link, nova_link_reason reason)
{
    reset_if_useful(link);
    disconnect(link);
    retry_later(link, reason);
}

static int begin_connection(nova_link *link, const nova_link_credentials *credentials)
{
    nova_session_http_error http = {0};
    nova_session_config cfg = credentials->session;
    uint64_t elapsed;
    int error = 0;
    if (!credentials->node_id || strlen(credentials->node_id) >= sizeof(link->node) ||
        !cfg.host) {
        retry_later(link, NOVA_LINK_REASON_RESOURCE);
        return 0;
    }
    memcpy(link->node, credentials->node_id, strlen(credentials->node_id) + 1);
    link->dial_start = link->cfg.ticks_ms(link->cfg.ctx);
    if (link->cfg.open(link->cfg.ctx, cfg.host, LINK_DIAL_MS, &link->io)) {
        retry_later(link, NOVA_LINK_REASON_UNREACHABLE);
        return 0;
    }
    link->socket_live = 1;
    elapsed = link->cfg.ticks_ms(link->cfg.ctx) - link->dial_start;
    if (elapsed >= LINK_DIAL_MS) {
        failed(link, NOVA_LINK_REASON_TIMEOUT);
        return 0;
    }
    cfg.step_timeout_ms = LINK_WRITE_MS;
    cfg.total_timeout_ms = LINK_DIAL_MS - (uint32_t)elapsed;
    cfg.http_error = &http;
    link->session = nova_session_open(&cfg, &link->io, &error);
    if (!link->session) {
        failed(link, session_reason(error, &http));
        return 0;
    }
    link->phase = PHASE_HELLO_START;
    return 0;
}

static int begin_hello(nova_link *link)
{
    char message[1024];
    nova_env_t env = {0};
    int64_t wall = link->cfg.now(link->cfg.ctx);
    int n;
    if (wall > 0) {
        env.now_ms = (uint64_t)wall > UINT64_MAX / 1000 ? UINT64_MAX : (uint64_t)wall * 1000;
    }
    env.node = link->node;
    if (link->cfg.random(link->cfg.ctx, env.random, sizeof(env.random))) {
        failed(link, NOVA_LINK_REASON_RESOURCE);
        return 0;
    }
    n = nova_build_hello(message, sizeof(message), &env, "esp32", LINK_MINOR);
    if (n < 0 || nova_session_send_start(link->session, NOVA_WS_TEXT,
            (const uint8_t *)message, (size_t)n)) {
        failed(link, NOVA_LINK_REASON_RESOURCE);
        return 0;
    }
    link->phase = PHASE_HELLO_SEND;
    return 0;
}

static int hello_step(nova_link *link, uint32_t max_ms)
{
    uint64_t now = link->cfg.ticks_ms(link->cfg.ctx);
    uint64_t elapsed = now - link->dial_start;
    int result;
    nova_ws_message message;
    nova_msg_t parsed;
    if (elapsed >= LINK_DIAL_MS) {
        failed(link, NOVA_LINK_REASON_TIMEOUT);
        return 0;
    }
    if (link->phase == PHASE_HELLO_START) {
        begin_hello(link);
        if (!link->session) {
            return 0;
        }
    }
    if (max_ms > LINK_DIAL_MS - elapsed) {
        max_ms = (uint32_t)(LINK_DIAL_MS - elapsed);
    }
    if (link->phase == PHASE_HELLO_SEND) {
        result = nova_session_send_step(link->session, max_ms);
        if (result < 0) {
            nova_session_http_error http = {0};
            failed(link, session_reason(result, &http));
        } else if (result == 1) {
            link->phase = PHASE_HELLO_WAIT;
            link->hello_start = link->cfg.ticks_ms(link->cfg.ctx);
        }
        return 0;
    }
    elapsed = now - link->hello_start;
    if (elapsed >= LINK_HELLO_MS) {
        failed(link, NOVA_LINK_REASON_TIMEOUT);
        return 0;
    }
    if (max_ms > LINK_HELLO_MS - elapsed) {
        max_ms = (uint32_t)(LINK_HELLO_MS - elapsed);
    }
    result = nova_session_poll(link->session, max_ms, &message);
    if (result < 0) {
        nova_session_http_error http = {0};
        failed(link, session_reason(result, &http));
        return 0;
    }
    if (!result || message.skipped || message.type != NOVA_WS_TEXT ||
        nova_parse((const char *)message.data, message.len, &parsed)) {
        return 0;
    }
    if (parsed.kind == NOVA_MSG_ERROR) {
        memcpy(link->core_reason, parsed.data.error.code, sizeof(link->core_reason));
        link->core_reason[sizeof(link->core_reason) - 1] = '\0';
        failed(link, NOVA_LINK_REASON_CORE);
        return 0;
    }
    if (parsed.kind != NOVA_MSG_HELLO_ACK || parsed.data.hello_ack.accepted_version != 1 ||
        parsed.data.hello_ack.accepted_minor < 5 || parsed.data.hello_ack.accepted_minor > LINK_MINOR ||
        parsed.data.hello_ack.heartbeat_interval_secs < 1 ||
        parsed.data.hello_ack.heartbeat_interval_secs > 3600) {
        failed(link, NOVA_LINK_REASON_VERSION);
        return 0;
    }
    now = link->cfg.ticks_ms(link->cfg.ctx);
    link->accepted_minor = parsed.data.hello_ack.accepted_minor;
    link->heartbeat_ms = (uint32_t)parsed.data.hello_ack.heartbeat_interval_secs * 1000;
    link->connected_at = now;
    link->last_activity = now;
    link->heartbeat_at = now;
    link->seen_activity = nova_session_activity(link->session);
    link->phase = PHASE_READY;
    link->successful_reply = 0;
    link->state = NOVA_LINK_CONNECTED;
    link->reason = NOVA_LINK_REASON_NONE;
    link->core_reason[0] = '\0';
    return 0;
}

static int start_heartbeat(nova_link *link)
{
    char message[512];
    nova_env_t env = {0};
    int64_t wall = link->cfg.now(link->cfg.ctx);
    int len;
    if (wall > 0) {
        env.now_ms = (uint64_t)wall > UINT64_MAX / 1000 ? UINT64_MAX : (uint64_t)wall * 1000;
    }
    env.node = link->node;
    if (link->cfg.random(link->cfg.ctx, env.random, sizeof(env.random))) {
        failed(link, NOVA_LINK_REASON_RESOURCE);
        return -1;
    }
    len = nova_build_heartbeat(message, sizeof(message), &env, env.now_ms);
    if (len < 0 || nova_session_send_start(link->session, NOVA_WS_TEXT,
            (const uint8_t *)message, (size_t)len)) {
        failed(link, NOVA_LINK_REASON_RESOURCE);
        return -1;
    }
    link->heartbeat_at = link->cfg.ticks_ms(link->cfg.ctx);
    link->phase = PHASE_HEART_SEND;
    return 0;
}

static int renewal_candidate(const uint8_t *data, size_t len)
{
    static const char marker[] = "\"cert.renew.result\"";
    if (len >= 65536) {
        return 1;
    }
    size_t limit = len < 512 ? len : 512;
    for (size_t i = 0; i + sizeof(marker) - 1 <= limit; i++) {
        if (!memcmp(data + i, marker, sizeof(marker) - 1)) {
            return 1;
        }
    }
    return 0;
}

static int ready_step(nova_link *link, uint32_t max_ms)
{
    uint64_t now = link->cfg.ticks_ms(link->cfg.ctx);
    uint64_t silent = now - link->last_activity;
    uint64_t heartbeat = now - link->heartbeat_at;
    uint64_t limit = (uint64_t)link->heartbeat_ms * 3;
    int result;
    nova_ws_message message;
    if (link->phase == PHASE_HEART_SEND) {
        result = nova_session_send_step(link->session, max_ms);
        if (result < 0) {
            nova_session_http_error http = {0};
            failed(link, session_reason(result, &http));
        } else if (result == 1) {
            link->phase = PHASE_READY;
        }
        return 0;
    }
    if (silent >= limit) {
        result = nova_session_poll(link->session, 0, &message);
        if (result < 0 || nova_session_activity(link->session) != link->seen_activity) {
            goto received;
        }
        failed(link, NOVA_LINK_REASON_SILENT);
        return 0;
    }
    if (link->phase == PHASE_READY && heartbeat >= link->heartbeat_ms &&
        start_heartbeat(link)) {
        return 0;
    }
    if (link->phase == PHASE_HEART_SEND) {
        result = nova_session_send_step(link->session, max_ms);
        if (result < 0) {
            nova_session_http_error http = {0};
            failed(link, session_reason(result, &http));
        } else if (result == 1) {
            link->phase = PHASE_READY;
        }
        return 0;
    }
    if (max_ms > link->heartbeat_ms - heartbeat) {
        max_ms = (uint32_t)(link->heartbeat_ms - heartbeat);
    }
    if (max_ms > limit - silent) {
        max_ms = (uint32_t)(limit - silent);
    }
    result = nova_session_poll(link->session, max_ms, &message);
received:
    if (nova_session_activity(link->session) != link->seen_activity) {
        link->seen_activity = nova_session_activity(link->session);
        link->last_activity = link->cfg.ticks_ms(link->cfg.ctx);
    }
    if (result < 0) {
        nova_session_http_error http = {0};
        failed(link, session_reason(result, &http));
    } else if (result == 1 && !message.skipped) {
        nova_msg_t parsed;
        if (message.type == NOVA_WS_BINARY) {
            if (link->cfg.message) {
                link->in_callback = 1;
                link->cfg.message(link->cfg.ctx, message.type, message.data, message.len);
                link->in_callback = 0;
            }
        } else if (message.type == NOVA_WS_TEXT && link->cfg.message &&
            renewal_candidate(message.data, message.len)) {
            link->in_callback = 1;
            link->cfg.message(link->cfg.ctx, message.type, message.data, message.len);
            link->in_callback = 0;
        } else if (message.type == NOVA_WS_TEXT &&
            !nova_parse((const char *)message.data, message.len, &parsed)) {
            if (link->cfg.message && parsed.kind != NOVA_MSG_HEARTBEAT &&
                parsed.kind != NOVA_MSG_HELLO_ACK) {
                link->in_callback = 1;
                link->cfg.message(link->cfg.ctx, message.type, message.data, message.len);
                link->in_callback = 0;
            }
        }
    }
    return 0;
}

static void idle_for(nova_link *link, uint32_t max_ms, uint64_t remaining)
{
    if (max_ms > remaining) {
        max_ms = (uint32_t)remaining;
    }
    if (max_ms) {
        link->cfg.idle(link->cfg.ctx, max_ms);
    }
}

int nova_link_step(nova_link *link, uint32_t max_ms)
{
    nova_link_credentials credentials;
    int64_t now;
    if (!link) {
        return -1;
    }
    if (link->stopped) {
        disconnect(link);
        link->state = NOVA_LINK_STOPPED;
        idle_for(link, max_ms, max_ms);
        return 0;
    }
    if (!link->network) {
        reset_if_useful(link);
        disconnect(link);
        link->state = NOVA_LINK_NETWORK_DOWN;
        idle_for(link, max_ms, max_ms);
        return 0;
    }
    if (link->session) {
        if (link->phase == PHASE_READY || link->phase == PHASE_HEART_SEND) {
            return ready_step(link, max_ms);
        }
        return hello_step(link, max_ms);
    }
    if (link->retry_pending &&
        link->cfg.ticks_ms(link->cfg.ctx) - link->retry_start < link->delay_ms) {
        link->state = NOVA_LINK_WAITING;
        idle_for(link, max_ms, link->delay_ms -
            (link->cfg.ticks_ms(link->cfg.ctx) - link->retry_start));
        return 0;
    }
    if (link->check_pending &&
        link->cfg.ticks_ms(link->cfg.ctx) - link->check_start < 1000) {
        idle_for(link, max_ms, 1000 -
            (link->cfg.ticks_ms(link->cfg.ctx) - link->check_start));
        return 0;
    }
    link->check_pending = 0;
    if (!link->cfg.clock_valid(link->cfg.ctx)) {
        disconnect(link);
        link->check_pending = 1;
        link->check_start = link->cfg.ticks_ms(link->cfg.ctx);
        link->state = NOVA_LINK_NO_CLOCK;
        return 0;
    }
    if (link->cfg.credentials(link->cfg.ctx, &credentials)) {
        disconnect(link);
        link->check_pending = 1;
        link->check_start = link->cfg.ticks_ms(link->cfg.ctx);
        link->state = NOVA_LINK_NO_CREDENTIALS;
        return 0;
    }
    now = link->cfg.now(link->cfg.ctx);
    if (now < credentials.not_before || now > credentials.not_after) {
        disconnect(link);
        link->state = now < credentials.not_before ? NOVA_LINK_CERT_NOT_YET_VALID :
            NOVA_LINK_CERT_EXPIRED;
        link->check_pending = 1;
        link->check_start = link->cfg.ticks_ms(link->cfg.ctx);
        link->cfg.release(link->cfg.ctx, &credentials);
        return 0;
    }
    link->retry_pending = 0;
    link->state = NOVA_LINK_CONNECTING;
    int result = begin_connection(link, &credentials);
    link->cfg.release(link->cfg.ctx, &credentials);
    return result;
}

int nova_link_send(nova_link *link, nova_ws_type type, const uint8_t *data, size_t len)
{
    int result;
    uint64_t start;
    uint64_t elapsed;
    nova_session_http_error http = {0};
    if (!link || link->state != NOVA_LINK_CONNECTED || !link->session || !link->network ||
        link->stopped || link->in_callback || (type != NOVA_WS_TEXT && type != NOVA_WS_BINARY)) {
        return -1;
    }
    start = link->cfg.ticks_ms(link->cfg.ctx);
    if (link->phase == PHASE_HEART_SEND) {
        result = nova_session_send_step(link->session, LINK_WRITE_MS);
        if (result != 1) {
            failed(link, result < 0 ? session_reason(result, &http) : NOVA_LINK_REASON_TIMEOUT);
            return -1;
        }
        link->phase = PHASE_READY;
    }
    elapsed = link->cfg.ticks_ms(link->cfg.ctx) - start;
    if (elapsed >= LINK_WRITE_MS) {
        failed(link, NOVA_LINK_REASON_TIMEOUT);
        return -1;
    }
    result = nova_session_send_start(link->session, type, data, len);
    if (result < 0) {
        failed(link, session_reason(result, &http));
        return result;
    }
    elapsed = link->cfg.ticks_ms(link->cfg.ctx) - start;
    if (elapsed >= LINK_WRITE_MS) {
        failed(link, NOVA_LINK_REASON_TIMEOUT);
        return -1;
    }
    result = nova_session_send_step(link->session, (uint32_t)(LINK_WRITE_MS - elapsed));
    if (result != 1) {
        failed(link, result < 0 ? session_reason(result, &http) : NOVA_LINK_REASON_TIMEOUT);
        return result < 0 ? result : -1;
    }
    return 0;
}
