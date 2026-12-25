#include "nova/session_tls.h"
#include "nova/bundle.h"
#include "nova/identity.h"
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
    uint8_t *ca;
    size_t ca_len;
    char *host;
    int transport_failed;
    int checked;
    int verification_error;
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
    result = nova_check_server_certificate(leaf->buffer, leaf->length, s->ca, s->ca_len,
        s->host, s->io.now(s->io.io));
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
    XFREE(s->ca, NULL, TEMP);
    XFREE(s->host, NULL, TEMP);
    nova_tls_wipe(s, sizeof(*s));
    XFREE(s, NULL, TEMP);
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

nova_session *nova_session_open(const nova_session_config *cfg, const nova_session_io *io,
    int *error)
{
    nova_session *s = NULL;
    size_t host_len;
    int ret = NOVA_SESSION_RESOURCE;
    if (error) {
        *error = NOVA_SESSION_TRANSPORT;
    }
    if (!error || !cfg || !io || !cfg->host || !cfg->ca_der || !cfg->ca_len ||
        cfg->ca_len > UINT32_MAX || !cfg->cert_der || !cfg->cert_len ||
        cfg->cert_len > INT32_MAX || !cfg->key_der || !cfg->key_len ||
        cfg->key_len > NOVA_IDENTITY_KEY_DER_MAX || !cfg->step_timeout_ms ||
        !cfg->total_timeout_ms || !io->recv || !io->send || !io->now || !io->ticks_ms ||
        !io->wait) {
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
    s->ca = XMALLOC(cfg->ca_len, NULL, TEMP);
    s->host = XMALLOC(host_len + 1, NULL, TEMP);
    if (!s->ca || !s->host) {
        goto fail;
    }
    memcpy(s->ca, cfg->ca_der, cfg->ca_len);
    s->ca_len = cfg->ca_len;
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
    *error = 0;
    return s;
fail:
    nova_session_free(s);
    *error = ret;
    return NULL;
}
