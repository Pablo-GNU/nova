#include "nova/session_tls.h"
#include "nova/bundle.h"
#include "nova/identity.h"
#include "nova/ws.h"
#include "cert_internal.h"
#include "tls_internal.h"

#include <string.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/memory.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

struct nova_session {
    WOLFSSL_CTX *ctx;
    WOLFSSL *ssl;
    nova_session_io io;
    nova_tls_io tls;
    nova_cert_anchor anchors[NOVA_SESSION_MAX_ANCHORS];
    size_t anchor_count;
    char *host;
    int transport_failed;
    int checked;
    int verification_error;
    WC_RNG rng;
    int rng_ready;
    nova_ws_reader *reader;
    uint8_t input[4096];
    size_t input_pos;
    size_t input_len;
    int fatal;
    uint8_t control[139];
    size_t control_len;
    size_t control_pos;
    int control_tried;
    uint8_t next_control[139];
    size_t next_control_len;
    uint64_t control_progress;
    uint64_t transport_written;
    uint64_t activity;
    uint8_t *out;
    size_t out_len;
    size_t out_pos;
    uint64_t out_started;
};

static int recv_data(void *ctx, uint8_t *buf, size_t len)
{
    nova_session *s = ctx;
    int n = s->io.recv(s->io.io, buf, len);
    if (n != NOVA_SESSION_IO_WANT && (n <= 0 || (size_t)n > len)) {
        s->transport_failed = 1;
    }
    return n;
}

static int send_data(void *ctx, const uint8_t *buf, size_t len)
{
    nova_session *s = ctx;
    int n = s->io.send(s->io.io, buf, len);
    if (n > 0 && (size_t)n <= len) {
        s->transport_written += (uint64_t)n;
    }
    if (n != NOVA_SESSION_IO_WANT && (n <= 0 || (size_t)n > len)) {
        s->transport_failed = 1;
    }
    return n;
}

static uint64_t ticks(void *ctx)
{
    nova_session *s = ctx;
    return s->io.ticks_ms(s->io.io);
}

static int wait_ready(void *ctx, int writing, uint32_t max_ms)
{
    nova_session *s = ctx;
    return s->io.wait(s->io.io, writing, max_ms);
}

static int cert_error(int code)
{
    if (code == NOVA_BUNDLE_EXPIRED) {
        return NOVA_SESSION_EXPIRED;
    }
    if (code == NOVA_BUNDLE_NOT_YET_VALID) {
        return NOVA_SESSION_NOT_YET_VALID;
    }
    return NOVA_SESSION_IDENTITY;
}

static int verify_peer(int preverified, WOLFSSL_X509_STORE_CTX *store)
{
    nova_session *s;
    WOLFSSL_BUFFER_INFO *leaf;
    int result;
    if (!store || !store->userCtx) {
        return 0;
    }
    s = store->userCtx;
    /* No trust anchors are installed in wolfSSL: only the leaf's unknown-issuer
     * error can be replaced, after checking these exact certificate bytes. */
    if (preverified || store->error != ASN_NO_SIGNER_E || store->error_depth != 0 ||
        store->totalCerts < 1 || !store->certs || !store->certs[0].buffer ||
        !store->certs[0].length) {
        return 0;
    }
    leaf = &store->certs[0];
    result = nova_check_server_certificate_any(leaf->buffer, leaf->length, s->anchors,
        s->anchor_count, s->host, s->io.now(s->io.io));
    s->checked = 1;
    if (result != 0) {
        s->verification_error = cert_error(result);
        return 0;
    }
    s->verification_error = 0;
    return 1;
}

static int protocol_ok(WOLFSSL *ssl)
{
    const char *version = wolfSSL_get_version(ssl);
    const char *cipher = wolfSSL_get_cipher(ssl);
    const char *group = wolfSSL_get_curve_name(ssl);
    return version && cipher && group && !strcmp(version, "TLSv1.3") &&
        !strcmp(cipher, "TLS_AES_256_GCM_SHA384") && !strcmp(group, "ML_KEM_1024");
}

void nova_session_free(nova_session *s)
{
    if (!s) {
        return;
    }
    if (s->ssl) {
        wolfSSL_free(s->ssl);
    }
    if (s->ctx) {
        /* wolfSSL frees its private-key DER with FreeKeyDer, which zeroes it. */
        wolfSSL_CTX_free(s->ctx);
    }
    nova_ws_reader_free(s->reader);
    if (s->rng_ready) {
        wc_FreeRng(&s->rng);
    }
    if (s->out) {
        nova_tls_wipe(s->out, s->out_len);
        XFREE(s->out, NULL, TEMP);
    }
    XFREE(s->host, NULL, TEMP);
    nova_tls_wipe(s, sizeof(*s));
    XFREE(s, NULL, TEMP);
}

static int wait_tls(nova_session *s, int result);

static int queue_control(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    uint8_t *frame = s->control;
    size_t *written = &s->control_len;
    int queued = s->control_len && s->control_tried;
    if (queued) {
        frame = s->next_control;
        written = &s->next_control_len;
    }
    if (nova_ws_frame_write(&s->rng, type, data, len, frame, 139, written)) {
        s->fatal = NOVA_SESSION_RESOURCE;
        return s->fatal;
    }
    if (!queued) {
        s->control_pos = 0;
        s->control_tried = 0;
        s->control_progress = ticks(s);
    }
    return 0;
}

/* 0 means drained; 1 means the caller's deadline ended, preserving the write. */
static int flush_control(nova_session *s, uint64_t start, uint32_t max_ms)
{
    while (s->control_len) {
        uint64_t now = ticks(s);
        uint64_t elapsed = now - start;
        uint64_t age = now - s->control_progress;
        uint64_t before = s->transport_written;
        int result;
        int error;
        uint64_t left;
        if (age >= s->tls.step_ms) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        if (max_ms && elapsed >= max_ms) {
            return 1;
        }
        s->control_tried = 1;
        result = wolfSSL_write(s->ssl, s->control + s->control_pos,
            (int)(s->control_len - s->control_pos));
        if (s->transport_written != before || result > 0) {
            s->control_progress = ticks(s);
        }
        if (result > 0) {
            s->control_pos += (size_t)result;
            if (s->control_pos == s->control_len) {
                s->control_len = s->next_control_len;
                if (s->control_len) {
                    memcpy(s->control, s->next_control, s->control_len);
                }
                s->next_control_len = 0;
                s->control_pos = 0;
                s->control_tried = 0;
                s->control_progress = ticks(s);
            }
            continue;
        }
        error = wolfSSL_get_error(s->ssl, result);
        if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
            s->fatal = s->transport_failed ? NOVA_SESSION_TRANSPORT : NOVA_SESSION_TLS;
            return s->fatal;
        }
        if (!max_ms) {
            return 1;
        }
        now = ticks(s);
        elapsed = now - start;
        age = now - s->control_progress;
        if (age >= s->tls.step_ms) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        if (elapsed >= max_ms) {
            return 1;
        }
        left = max_ms - elapsed;
        if (left > s->tls.step_ms - age) {
            left = s->tls.step_ms - age;
        }
        if (s->io.wait(s->io.io, error == WOLFSSL_ERROR_WANT_WRITE, (uint32_t)left) < 0) {
            s->fatal = NOVA_SESSION_CANCELLED;
            return s->fatal;
        }
    }
    return 0;
}

static int send_start(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    if (!s) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (s->fatal) {
        return s->fatal;
    }
    if (s->out) {
        return NOVA_SESSION_PROTOCOL;
    }
    if ((type != NOVA_WS_TEXT && type != NOVA_WS_BINARY && type != NOVA_WS_CLOSE) ||
        (!data && len) || len > NOVA_WS_MESSAGE_MAX) {
        return NOVA_SESSION_PROTOCOL;
    }
    s->out = XMALLOC(len + 14, NULL, TEMP);
    if (!s->out) {
        s->fatal = NOVA_SESSION_RESOURCE;
        return s->fatal;
    }
    if (nova_ws_frame_write(&s->rng, type, data, len, s->out, len + 14, &s->out_len)) {
        XFREE(s->out, NULL, TEMP);
        s->out = NULL;
        s->fatal = NOVA_SESSION_RESOURCE;
        return s->fatal;
    }
    s->out_pos = 0;
    s->out_started = ticks(s);
    return 0;
}

int nova_session_send_start(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    if (type != NOVA_WS_TEXT && type != NOVA_WS_BINARY) {
        return s && s->fatal ? s->fatal : NOVA_SESSION_PROTOCOL;
    }
    return send_start(s, type, data, len);
}

static int send_sync(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    int ret = send_start(s, type, data, len);
    if (ret) {
        return ret;
    }
    ret = nova_session_send_step(s, s->tls.step_ms);
    if (ret == 0) {
        s->fatal = NOVA_SESSION_TIMEOUT;
        return s->fatal;
    }
    return ret == 1 ? 0 : ret;
}

int nova_session_send(nova_session *s, nova_ws_type type, const uint8_t *data, size_t len)
{
    if (s && !s->fatal && !s->out &&
        ((type != NOVA_WS_TEXT && type != NOVA_WS_BINARY) || (!data && len) ||
         len > NOVA_WS_MESSAGE_MAX)) {
        s->fatal = NOVA_SESSION_PROTOCOL;
        return s->fatal;
    }
    return send_sync(s, type, data, len);
}

int nova_session_send_step(nova_session *s, uint32_t max_ms)
{
    uint64_t start;
    int control;
    if (!s) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (s->fatal) {
        return s->fatal;
    }
    if (!s->out) {
        return NOVA_SESSION_PROTOCOL;
    }
    start = ticks(s);
    uint64_t age = start - s->out_started;
    if (age >= s->tls.step_ms) {
        s->fatal = NOVA_SESSION_TIMEOUT;
        return s->fatal;
    }
    if (max_ms > s->tls.step_ms - age) {
        max_ms = (uint32_t)(s->tls.step_ms - age);
    }
    control = flush_control(s, start, max_ms);
    if (control < 0) {
        return control;
    }
    if (control == 1) {
        if (ticks(s) - s->out_started >= s->tls.step_ms) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        return 0;
    }
    for (;;) {
        uint64_t now = ticks(s);
        uint64_t elapsed = now - start;
        uint64_t age = now - s->out_started;
        int result;
        int error;
        uint64_t left;
        if (age >= s->tls.step_ms) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        if (max_ms && elapsed >= max_ms) {
            return 0;
        }
        result = wolfSSL_write(s->ssl, s->out + s->out_pos, (int)(s->out_len - s->out_pos));
        if (result > 0) {
            s->out_pos += (size_t)result;
            if (s->out_pos == s->out_len) {
                nova_tls_wipe(s->out, s->out_len);
                XFREE(s->out, NULL, TEMP);
                s->out = NULL;
                s->out_len = 0;
                s->out_pos = 0;
                return 1;
            }
            if (!max_ms) {
                return 0;
            }
            continue;
        }
        error = wolfSSL_get_error(s->ssl, result);
        if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
            s->fatal = s->transport_failed ? NOVA_SESSION_TRANSPORT : NOVA_SESSION_TLS;
            return s->fatal;
        }
        if (!max_ms) {
            return 0;
        }
        now = ticks(s);
        elapsed = now - start;
        age = now - s->out_started;
        if (age >= s->tls.step_ms) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        if (elapsed >= max_ms) {
            return 0;
        }
        left = max_ms - elapsed;
        if (left > s->tls.step_ms - age) {
            left = s->tls.step_ms - age;
        }
        if (s->io.wait(s->io.io, error == WOLFSSL_ERROR_WANT_WRITE, (uint32_t)left) < 0) {
            s->fatal = NOVA_SESSION_CANCELLED;
            return s->fatal;
        }
    }
}

int nova_session_poll(nova_session *s, uint32_t max_ms, nova_ws_message *message)
{
    uint64_t start;
    int read_once = 0;
    if (!s) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (s->fatal) {
        return s->fatal;
    }
    if (s->out) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (!message) {
        s->fatal = NOVA_SESSION_PROTOCOL;
        return s->fatal;
    }
    start = ticks(s);
    for (;;) {
        int n;
        int error;
        int control = flush_control(s, start, 0);
        uint64_t elapsed = ticks(s) - start;
        if (control < 0) {
            return control;
        }
        if (max_ms && elapsed >= max_ms) {
            return 0;
        }
        if (control == 1 && s->input_pos == s->input_len && read_once) {
            if (!max_ms) {
                return 0;
            }
            control = flush_control(s, start, max_ms);
            if (control < 0) {
                return control;
            }
            if (control == 1) {
                return 0;
            }
        }
        if (s->input_pos < s->input_len) {
            size_t used;
            int ret = nova_ws_reader_feed(s->reader, s->input + s->input_pos,
                s->input_len - s->input_pos, &used, message);
            s->input_pos += used;
            if (ret < 0) {
                s->fatal = ret == NOVA_WS_ERROR_RESOURCE ? NOVA_SESSION_RESOURCE :
                    NOVA_SESSION_PROTOCOL;
                return s->fatal;
            }
            if (ret == 1) {
                s->activity++;
                if (message->type == NOVA_WS_PING || message->type == NOVA_WS_CLOSE) {
                    ret = queue_control(s, message->type == NOVA_WS_PING ? NOVA_WS_PONG :
                        NOVA_WS_CLOSE, message->data, message->len);
                    if (message->type == NOVA_WS_CLOSE) {
                        if (!ret) {
                            (void)flush_control(s, start, max_ms);
                        }
                        s->fatal = NOVA_SESSION_CLOSED;
                        return s->fatal;
                    }
                    if (ret) {
                        return ret;
                    }
                    continue;
                }
                if (message->type == NOVA_WS_PONG) {
                    continue;
                }
                return 1;
            }
        }
        if (!max_ms && read_once) {
            return 0;
        }
        read_once = 1;
        n = wolfSSL_read(s->ssl, s->input, sizeof(s->input));
        if (n > 0) {
            s->input_pos = 0;
            s->input_len = (size_t)n;
            continue;
        }
        error = wolfSSL_get_error(s->ssl, n);
        if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
            s->fatal = error == WOLFSSL_ERROR_ZERO_RETURN ? NOVA_SESSION_CLOSED :
                s->transport_failed ? NOVA_SESSION_TRANSPORT : NOVA_SESSION_TLS;
            return s->fatal;
        }
        if (!max_ms) {
            return 0;
        }
        if (control == 1) {
            control = flush_control(s, start, max_ms);
            if (control < 0) {
                return control;
            }
            if (control == 1) {
                return 0;
            }
            continue;
        }
        elapsed = ticks(s) - start;
        if (elapsed >= max_ms) {
            return 0;
        }
        if (s->io.wait(s->io.io, error == WOLFSSL_ERROR_WANT_WRITE,
                (uint32_t)(max_ms - elapsed)) < 0) {
            s->fatal = NOVA_SESSION_CANCELLED;
            return s->fatal;
        }
    }
}

uint64_t nova_session_activity(const nova_session *s)
{
    return s ? s->activity : 0;
}

int nova_session_close(nova_session *s)
{
    int ret;
    if (!s) {
        return NOVA_SESSION_PROTOCOL;
    }
    if (s->fatal) {
        return s->fatal;
    }
    if (s->out) {
        return NOVA_SESSION_PROTOCOL;
    }
    uint64_t start = ticks(s);
    ret = send_sync(s, NOVA_WS_CLOSE, NULL, 0);
    if (ret) {
        return ret;
    }
    s->tls.start = start;
    s->tls.step = start;
    s->tls.total_ms = s->tls.step_ms;
    for (;;) {
        int result;
        if (nova_tls_deadline(&s->tls)) {
            s->fatal = NOVA_SESSION_TIMEOUT;
            return s->fatal;
        }
        result = wolfSSL_shutdown(s->ssl);
        if (result == WOLFSSL_SUCCESS || result == WOLFSSL_SHUTDOWN_NOT_DONE) {
            s->fatal = NOVA_SESSION_CLOSED;
            return 0;
        }
        ret = wait_tls(s, result);
        if (ret) {
            s->fatal = ret;
            return ret;
        }
    }
}

static int handshake(nova_session *s)
{
    for (;;) {
        int result;
        int wait_result;
        if (nova_tls_deadline(&s->tls)) {
            return NOVA_SESSION_TIMEOUT;
        }
        result = wolfSSL_connect(s->ssl);
        if (result == WOLFSSL_SUCCESS) {
            if (!s->checked || s->verification_error || !protocol_ok(s->ssl)) {
                return s->verification_error ? s->verification_error : NOVA_SESSION_TLS;
            }
            return 0;
        }
        if (s->verification_error) {
            return s->verification_error;
        }
        wait_result = nova_tls_wait(&s->tls, s->ssl, result);
        if (wait_result == NOVA_TLS_TIMEOUT) {
            return NOVA_SESSION_TIMEOUT;
        }
        if (wait_result == NOVA_TLS_CANCELLED) {
            return NOVA_SESSION_CANCELLED;
        }
        if (wait_result != 0) {
            return s->transport_failed ? NOVA_SESSION_TRANSPORT : NOVA_SESSION_TLS;
        }
    }
}

static int wait_tls(nova_session *s, int result)
{
    int ret = nova_tls_wait(&s->tls, s->ssl, result);
    if (ret == NOVA_TLS_TIMEOUT) {
        return NOVA_SESSION_TIMEOUT;
    }
    if (ret == NOVA_TLS_CANCELLED) {
        return NOVA_SESSION_CANCELLED;
    }
    if (ret) {
        return s->transport_failed ? NOVA_SESSION_TRANSPORT : NOVA_SESSION_TLS;
    }
    return 0;
}

static int upgrade(nova_session *s, const nova_session_config *cfg)
{
    uint8_t nonce[16];
    nova_ws_upgrade *u = NULL;
    const uint8_t *request;
    size_t length;
    size_t pos = 0;
    int ret = NOVA_SESSION_RESOURCE;
    if (wc_InitRng(&s->rng) != 0) {
        return ret;
    }
    s->rng_ready = 1;
    if (wc_RNG_GenerateBlock(&s->rng, nonce, sizeof(nonce)) != 0) {
        return ret;
    }
    u = nova_ws_upgrade_new(s->host, nonce);
    s->reader = nova_ws_reader_new(cfg->keep_limit);
    if (!u || !s->reader) {
        goto done;
    }
    request = nova_ws_upgrade_request(u, &length);
    while (pos < length) {
        int n;
        if (nova_tls_deadline(&s->tls)) {
            ret = NOVA_SESSION_TIMEOUT;
            goto done;
        }
        n = wolfSSL_write(s->ssl, request + pos, (int)(length - pos));
        if (n > 0) {
            pos += (size_t)n;
        } else {
            ret = wait_tls(s, n);
            if (ret) {
                goto done;
            }
        }
    }
    for (;;) {
        int n;
        size_t used;
        if (nova_tls_deadline(&s->tls)) {
            ret = NOVA_SESSION_TIMEOUT;
            goto done;
        }
        n = wolfSSL_read(s->ssl, s->input, sizeof(s->input));
        if (n <= 0) {
            ret = wait_tls(s, n);
            if (ret) {
                goto done;
            }
            continue;
        }
        ret = nova_ws_upgrade_feed(u, s->input, (size_t)n, &used);
        if (ret < 0) {
            ret = NOVA_SESSION_PROTOCOL;
            goto done;
        }
        if (ret == 1) {
            int status = nova_ws_upgrade_status(u);
            if (status != 101) {
                if (cfg->http_error) {
                    const char *reason = nova_ws_upgrade_reason(u);
                    cfg->http_error->status = status;
                    if (reason) {
                        size_t n = strlen(reason);
                        if (n >= sizeof(cfg->http_error->reason)) {
                            n = sizeof(cfg->http_error->reason) - 1;
                        }
                        memcpy(cfg->http_error->reason, reason, n);
                        cfg->http_error->reason[n] = '\0';
                    }
                }
                ret = NOVA_SESSION_HTTP;
                goto done;
            }
            s->input_pos = used;
            s->input_len = (size_t)n;
            ret = 0;
            goto done;
        }
    }
done:
    nova_ws_upgrade_free(u);
    return ret;
}

nova_session *nova_session_open(const nova_session_config *cfg, const nova_session_io *io,
    int *error)
{
    nova_session *s = NULL;
    size_t host_len;
    int ret = NOVA_SESSION_RESOURCE;
    if (error) {
        *error = NOVA_SESSION_TRANSPORT;
    }
    if (cfg && cfg->http_error) {
        memset(cfg->http_error, 0, sizeof(*cfg->http_error));
    }
    if (!error || !cfg || !io || !cfg->host ||
        cfg->anchor_count > NOVA_SESSION_MAX_ANCHORS ||
        (cfg->anchor_count && !cfg->anchors) ||
        (!cfg->anchor_count && (!cfg->ca_der || !cfg->ca_len || cfg->ca_len > UINT32_MAX)) ||
        !cfg->cert_der || !cfg->cert_len ||
        cfg->cert_len > INT32_MAX || !cfg->key_der || !cfg->key_len ||
        cfg->key_len > NOVA_IDENTITY_KEY_DER_MAX || !cfg->step_timeout_ms ||
        !cfg->total_timeout_ms || cfg->keep_limit > NOVA_WS_MESSAGE_MAX || !io->recv ||
        !io->send || !io->now || !io->ticks_ms || !io->wait) {
        return NULL;
    }
    host_len = strlen(cfg->host);
    if (!host_len || host_len > 253) {
        *error = NOVA_SESSION_IDENTITY;
        return NULL;
    }
    s = XMALLOC(sizeof(*s), NULL, TEMP);
    if (!s) {
        goto fail;
    }
    memset(s, 0, sizeof(*s));
    s->io = *io;
    if (cfg->anchor_count) {
        for (size_t i = 0; i < cfg->anchor_count; i++) {
            if (!cfg->anchors[i].der || !cfg->anchors[i].len ||
                cfg->anchors[i].len > UINT32_MAX) {
                goto fail;
            }
            s->anchors[i].der = cfg->anchors[i].der;
            s->anchors[i].len = cfg->anchors[i].len;
        }
        s->anchor_count = cfg->anchor_count;
    } else {
        s->anchors[0].der = cfg->ca_der;
        s->anchors[0].len = cfg->ca_len;
        s->anchor_count = 1;
    }
    s->host = XMALLOC(host_len + 1, NULL, TEMP);
    if (!s->host) {
        goto fail;
    }
    memcpy(s->host, cfg->host, host_len + 1);
    s->tls.recv = recv_data;
    s->tls.send = send_data;
    s->tls.ticks_ms = ticks;
    s->tls.wait = wait_ready;
    s->tls.io = s;
    s->tls.start = ticks(s);
    s->tls.step = s->tls.start;
    s->tls.step_ms = cfg->step_timeout_ms;
    s->tls.total_ms = cfg->total_timeout_ms;
    s->ctx = wolfSSL_CTX_new(wolfTLSv1_3_client_method());
    if (!s->ctx || nova_tls_configure_client(s->ctx) ||
        wolfSSL_CTX_use_certificate_buffer(s->ctx, cfg->cert_der, (long)cfg->cert_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_use_PrivateKey_buffer(s->ctx, cfg->key_der, (long)cfg->key_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS) {
        goto fail;
    }
    wolfSSL_CTX_set_verify(s->ctx, WOLFSSL_VERIFY_PEER, verify_peer);
    s->ssl = wolfSSL_new(s->ctx);
    if (!s->ssl || wolfSSL_UseKeyShare(s->ssl, WOLFSSL_ML_KEM_1024) != WOLFSSL_SUCCESS) {
        goto fail;
    }
    nova_tls_attach(s->ssl, &s->tls);
    wolfSSL_SetCertCbCtx(s->ssl, s);
    ret = handshake(s);
    if (ret) {
        goto fail;
    }
    s->tls.step = ticks(s);
    ret = upgrade(s, cfg);
    if (ret) {
        goto fail;
    }
    *error = 0;
    return s;
fail:
    nova_session_free(s);
    *error = ret;
    return NULL;
}
