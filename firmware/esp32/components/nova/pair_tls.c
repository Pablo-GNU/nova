#include "nova/pair_tls.h"
#include "pair_tls_internal.h"

#include <string.h>
#include <wolfssl/ssl.h>
#include <wolfssl/wolfio.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER
#define CERT_CAP 8192u
#define STEP_MS NOVA_PAIR_STEP_MS
#define TOTAL_MS NOVA_PAIR_TOTAL_MS

static const uint8_t algorithm[] = {
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13
};
static const uint8_t subject[] = {
    0x30, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03,
    0x0c, 0x04, 0x6e, 0x6f, 0x76, 0x61
};
/* The pinned pairing verifier ignores dates; fixed DER avoids relying on the clock. */
static const uint8_t validity[] = {
    0x30, 0x22, 0x18, 0x0f, '2', '0', '2', '0', '0', '1', '0', '1',
    '0', '0', '0', '0', '0', '0', 'Z', 0x18, 0x0f, '9', '9', '9', '9',
    '1', '2', '3', '1', '2', '3', '5', '9', '5', '9', 'Z'
};

typedef struct {
    const nova_pair_io *io;
    uint64_t start;
    uint64_t step;
} tls_io;

static void wipe(void *ptr, size_t len)
{
    volatile uint8_t *p = ptr;
    while (len--) {
        *p++ = 0;
    }
}

static void header(uint8_t *p, uint8_t tag, size_t len)
{
    p[0] = tag;
    p[1] = 0x82;
    p[2] = (uint8_t)(len >> 8);
    p[3] = (uint8_t)len;
}

/* Encode the self-signed ML-DSA certificate without requiring wolfSSL CERT_GEN. */
static int certificate(const nova_pairing_config *cfg, uint8_t *out, size_t *out_len)
{
    wc_MlDsaKey *key = NULL;
    uint8_t serial[16];
    word32 index = 0;
    word32 sig_len = WC_MLDSA_87_SIG_SIZE;
    size_t pos = 8;
    size_t spki_len;
    size_t info_len;
    int initialized = 0;
    int ret = -1;
    key = XMALLOC(sizeof(*key), NULL, TEMP);
    if (!key || wc_RNG_GenerateBlock(cfg->rng, serial, sizeof(serial)) != 0) {
        goto done;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        goto done;
    }
    initialized = 1;
    if (wc_MlDsaKey_SetParams(key, WC_ML_DSA_87) != 0 ||
        wc_MlDsaKey_PrivateKeyDecode(key, cfg->key_der, (word32)cfg->key_der_len, &index) != 0 ||
        wc_MlDsaKey_CheckKey(key) != 0) {
        goto done;
    }
    out[pos++] = 0xa0;
    out[pos++] = 3;
    out[pos++] = 2;
    out[pos++] = 1;
    out[pos++] = 2;
    out[pos++] = 2;
    out[pos++] = sizeof(serial);
    serial[0] = (serial[0] & 0x7f) | 1;
    memcpy(out + pos, serial, sizeof(serial));
    pos += sizeof(serial);
    memcpy(out + pos, algorithm, sizeof(algorithm));
    pos += sizeof(algorithm);
    memcpy(out + pos, subject, sizeof(subject));
    pos += sizeof(subject);
    memcpy(out + pos, validity, sizeof(validity));
    pos += sizeof(validity);
    memcpy(out + pos, subject, sizeof(subject));
    pos += sizeof(subject);
    if (nova_identity_spki(cfg->key_der, cfg->key_der_len, out + pos,
            NOVA_IDENTITY_SPKI_DER_MAX, &spki_len) != 0) {
        goto done;
    }
    pos += spki_len;
    info_len = pos - 4;
    header(out + 4, 0x30, info_len - 4);
    memcpy(out + pos, algorithm, sizeof(algorithm));
    pos += sizeof(algorithm);
    header(out + pos, 0x03, WC_MLDSA_87_SIG_SIZE + 1);
    pos += 4;
    out[pos++] = 0;
    if (pos + WC_MLDSA_87_SIG_SIZE > CERT_CAP) {
        goto done;
    }
    header(out, 0x30, pos + WC_MLDSA_87_SIG_SIZE - 4);
    if (wc_MlDsaKey_SignCtx(key, NULL, 0, out + pos, &sig_len, out + 4,
            (word32)info_len, cfg->rng) != 0 || sig_len != WC_MLDSA_87_SIG_SIZE) {
        goto done;
    }
    *out_len = pos + sig_len;
    ret = 0;
done:
    if (initialized) {
        wc_MlDsaKey_Free(key);
    }
    if (key) {
        wipe(key, sizeof(*key));
        XFREE(key, NULL, TEMP);
    }
    return ret;
}

static int io_recv(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    tls_io *state = ctx;
    int ret;
    (void)ssl;
    ret = state->io->recv(state->io->io, (uint8_t *)buf, (size_t)len);
    if (ret == NOVA_IO_WANT) {
        return WOLFSSL_CBIO_ERR_WANT_READ;
    }
    if (ret == 0) {
        return WOLFSSL_CBIO_ERR_CONN_CLOSE;
    }
    if (ret < 0 || ret > len) {
        return WOLFSSL_CBIO_ERR_GENERAL;
    }
    return ret;
}

static int io_send(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    tls_io *state = ctx;
    int ret;
    (void)ssl;
    ret = state->io->send(state->io->io, (const uint8_t *)buf, (size_t)len);
    if (ret == NOVA_IO_WANT) {
        return WOLFSSL_CBIO_ERR_WANT_WRITE;
    }
    if (ret <= 0 || ret > len) {
        return WOLFSSL_CBIO_ERR_GENERAL;
    }
    return ret;
}

static int wait_tls(tls_io *state, WOLFSSL *ssl, int ret)
{
    int error = wolfSSL_get_error(ssl, ret);
    uint64_t now = state->io->ticks_ms(state->io->io);
    uint64_t total = now - state->start;
    uint64_t step = now - state->step;
    uint64_t left;
    if (total >= TOTAL_MS || step >= STEP_MS) {
        return NOVA_PAIR_TIMEOUT;
    }
    if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
        return NOVA_PAIR_TLS_ERROR;
    }
    left = TOTAL_MS - total;
    if (left > STEP_MS - step) {
        left = STEP_MS - step;
    }
    if (state->io->wait(state->io->io, error == WOLFSSL_ERROR_WANT_WRITE,
            (uint32_t)left) < 0) {
        return NOVA_PAIR_CANCELLED;
    }
    return 0;
}

static int deadline(tls_io *state)
{
    uint64_t now = state->io->ticks_ms(state->io->io);
    return now - state->start >= TOTAL_MS || now - state->step >= STEP_MS;
}

static int handshake(tls_io *state, WOLFSSL *ssl)
{
    for (;;) {
        int ret;
        int rc;
        if (deadline(state)) {
            return NOVA_PAIR_TIMEOUT;
        }
        ret = wolfSSL_accept(ssl);
        if (ret == WOLFSSL_SUCCESS) {
            state->step = state->io->ticks_ms(state->io->io);
            return 0;
        }
        rc = wait_tls(state, ssl, ret);
        if (rc) {
            return rc;
        }
    }
}

static int send_pending(tls_io *state, WOLFSSL *ssl, nova_pairing *pair)
{
    size_t len;
    const uint8_t *data = nova_pairing_output(pair, &len);
    if (!len) {
        return 0;
    }
    state->step = state->io->ticks_ms(state->io->io);
    while (len) {
        int ret;
        int rc;
        if (deadline(state)) {
            return NOVA_PAIR_TIMEOUT;
        }
        ret = wolfSSL_write(ssl, data, (int)len);
        if (ret > 0) {
            nova_pairing_sent(pair, (size_t)ret);
            data = nova_pairing_output(pair, &len);
            continue;
        }
        rc = wait_tls(state, ssl, ret);
        if (rc) {
            return rc;
        }
    }
    state->step = state->io->ticks_ms(state->io->io);
    return 0;
}

static int conversation(tls_io *state, WOLFSSL *ssl, nova_pairing *pair)
{
    uint8_t buf[2048];
    int failure = NOVA_PAIR_PROTOCOL;
    int committed = 0;
    for (;;) {
        int rc = send_pending(state, ssl, pair);
        if (rc) {
            return committed ? NOVA_PAIR_UNACKNOWLEDGED : rc;
        }
        nova_pair_state phase = nova_pairing_state(pair);
        if (phase == NOVA_PAIR_BOUND) {
            return 0;
        }
        if (phase == NOVA_PAIR_FAILED) {
            return committed ? NOVA_PAIR_UNACKNOWLEDGED : failure;
        }
        if (phase == NOVA_PAIR_COMMIT) {
#ifdef NOVA_PAIR_TEST_HOOKS
            nova_pair_test_commit_ready(state->io->io);
#endif
            if (deadline(state)) {
                return NOVA_PAIR_TIMEOUT;
            }
            const nova_bundle *result = nova_pairing_result(pair);
            if (!result) {
                return NOVA_PAIR_PROTOCOL;
            }
            int stored = state->io->commit(state->io->io, result) == 0;
            committed = stored;
            nova_pairing_committed(pair, stored);
            if (!stored) {
                failure = NOVA_PAIR_STORAGE;
            }
            continue;
        }
        if (deadline(state)) {
            return NOVA_PAIR_TIMEOUT;
        }
        int n = wolfSSL_read(ssl, buf, sizeof(buf));
        if (n > 0) {
            int complete = memchr(buf, '\n', (size_t)n) != NULL;
            if (nova_pairing_receive(pair, buf, (size_t)n, state->io->now(state->io->io))) {
                size_t pending;
                (void)nova_pairing_output(pair, &pending);
                failure = pending ? NOVA_PAIR_REJECTED : NOVA_PAIR_PROTOCOL;
            }
            if (complete) {
                state->step = state->io->ticks_ms(state->io->io);
            }
            continue;
        }
        rc = wait_tls(state, ssl, n);
        if (rc) {
            return rc;
        }
    }
}

static void close_tls(tls_io *state, WOLFSSL *ssl)
{
    state->step = state->io->ticks_ms(state->io->io);
    while (!deadline(state)) {
        int ret = wolfSSL_shutdown(ssl);
        if (ret >= 0 || wait_tls(state, ssl, ret) != 0) {
            break;
        }
    }
}

static int serve(const nova_pairing_config *cfg, const char *core, const char *fingerprint,
    const nova_pair_io *io)
{
    WOLFSSL_CTX *ctx = NULL;
    WOLFSSL *ssl = NULL;
    nova_pairing *pair = NULL;
    uint8_t *der = NULL;
    size_t der_len = 0;
    tls_io state;
    int group = WOLFSSL_ML_KEM_1024;
    int ret = NOVA_PAIR_RESOURCE;
    if (!cfg || !cfg->rng || !cfg->key_der || !cfg->key_der_len ||
        cfg->key_der_len > NOVA_IDENTITY_KEY_DER_MAX || !io || !io->recv || !io->send ||
        !io->now || !io->ticks_ms || !io->wait || !io->commit) {
        return NOVA_PAIR_PROTOCOL;
    }
    state.io = io;
    state.start = io->ticks_ms(io->io);
    state.step = state.start;
    der = XMALLOC(CERT_CAP, NULL, TEMP);
    if (!der || certificate(cfg, der, &der_len)) {
        goto done;
    }
    ctx = wolfSSL_CTX_new(wolfTLSv1_3_server_method());
    if (!ctx) {
        goto done;
    }
    wolfSSL_CTX_SetIORecv(ctx, io_recv);
    wolfSSL_CTX_SetIOSend(ctx, io_send);
    wolfSSL_CTX_set_verify(ctx, WOLFSSL_VERIFY_NONE, NULL);
    (void)wolfSSL_CTX_set_session_cache_mode(ctx, WOLFSSL_SESS_CACHE_OFF);
    if (wolfSSL_CTX_no_ticket_TLSv13(ctx) != 0 ||
        wolfSSL_CTX_set_cipher_list(ctx, "TLS13-AES256-GCM-SHA384") != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_set_groups(ctx, &group, 1) != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_use_certificate_buffer(ctx, der, (long)der_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_use_PrivateKey_buffer(ctx, cfg->key_der, (long)cfg->key_der_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS) {
        goto done;
    }
    ssl = wolfSSL_new(ctx);
    if (!ssl) {
        goto done;
    }
    wolfSSL_SetIOReadCtx(ssl, &state);
    wolfSSL_SetIOWriteCtx(ssl, &state);
    ret = handshake(&state, ssl);
    if (ret) {
        goto done;
    }
    pair = core ? nova_pairing_new_bound(core, fingerprint) : nova_pairing_new(cfg);
    if (!pair) {
        ret = NOVA_PAIR_RESOURCE;
        goto done;
    }
    ret = conversation(&state, ssl, pair);
    close_tls(&state, ssl);
done:
    nova_pairing_free(pair);
    if (ssl) {
        wolfSSL_free(ssl);
    }
    if (ctx) {
        wolfSSL_CTX_free(ctx);
    }
    XFREE(der, NULL, TEMP);
    return ret;
}

int nova_pair_serve(const nova_pairing_config *cfg, const nova_pair_io *io)
{
    return serve(cfg, NULL, NULL, io);
}

int nova_pair_serve_bound(const nova_pairing_config *cfg, const char *core,
    const char *cert, const nova_pair_io *io)
{
    if (!core || !cert) {
        return NOVA_PAIR_PROTOCOL;
    }
    return serve(cfg, core, cert, io);
}
