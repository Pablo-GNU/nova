#include "tls_internal.h"
#include "nova/pair_tls.h"

#include <wolfssl/wolfio.h>

void nova_tls_wipe(void *ptr, size_t len)
{
    volatile uint8_t *p = ptr;
    while (len--) {
        *p++ = 0;
    }
}

static int recv_cb(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    nova_tls_io *state = ctx;
    int ret;
    (void)ssl;
    ret = state->recv(state->io, (uint8_t *)buf, (size_t)len);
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

static int send_cb(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    nova_tls_io *state = ctx;
    int ret;
    (void)ssl;
    ret = state->send(state->io, (const uint8_t *)buf, (size_t)len);
    if (ret == NOVA_IO_WANT) {
        return WOLFSSL_CBIO_ERR_WANT_WRITE;
    }
    if (ret <= 0 || ret > len) {
        return WOLFSSL_CBIO_ERR_GENERAL;
    }
    return ret;
}

static int configure(WOLFSSL_CTX *ctx, int server)
{
    int group = WOLFSSL_ML_KEM_1024;
    if (!ctx) {
        return -1;
    }
    wolfSSL_CTX_SetIORecv(ctx, recv_cb);
    wolfSSL_CTX_SetIOSend(ctx, send_cb);
    (void)wolfSSL_CTX_set_session_cache_mode(ctx, WOLFSSL_SESS_CACHE_OFF);
    if ((server && wolfSSL_CTX_no_ticket_TLSv13(ctx) != 0) ||
        wolfSSL_CTX_set_cipher_list(ctx, "TLS13-AES256-GCM-SHA384") != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_set_groups(ctx, &group, 1) != WOLFSSL_SUCCESS) {
        return -1;
    }
    return 0;
}

int nova_tls_configure(WOLFSSL_CTX *ctx)
{
    return configure(ctx, 1);
}

int nova_tls_configure_client(WOLFSSL_CTX *ctx)
{
    return configure(ctx, 0);
}

void nova_tls_attach(WOLFSSL *ssl, nova_tls_io *io)
{
    wolfSSL_SetIOReadCtx(ssl, io);
    wolfSSL_SetIOWriteCtx(ssl, io);
}

int nova_tls_deadline(const nova_tls_io *io)
{
    uint64_t now = io->ticks_ms(io->io);
    return now - io->start >= io->total_ms || now - io->step >= io->step_ms;
}

int nova_tls_wait(nova_tls_io *io, WOLFSSL *ssl, int ret)
{
    int error = wolfSSL_get_error(ssl, ret);
    uint64_t now = io->ticks_ms(io->io);
    uint64_t total = now - io->start;
    uint64_t step = now - io->step;
    uint64_t left;
    if (total >= io->total_ms || step >= io->step_ms) {
        return NOVA_TLS_TIMEOUT;
    }
    if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
        return NOVA_TLS_ERROR;
    }
    left = io->total_ms - total;
    if (left > io->step_ms - step) {
        left = io->step_ms - step;
    }
    if (io->wait(io->io, error == WOLFSSL_ERROR_WANT_WRITE, (uint32_t)left) < 0) {
        return NOVA_TLS_CANCELLED;
    }
    return 0;
}
