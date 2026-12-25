#ifndef NOVA_TLS_INTERNAL_H
#define NOVA_TLS_INTERNAL_H

#include <stddef.h>
#include <stdint.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>

enum {
    NOVA_TLS_ERROR = -1,
    NOVA_TLS_TIMEOUT = -2,
    NOVA_TLS_CANCELLED = -6
};

typedef struct {
    int (*recv)(void *, uint8_t *, size_t);
    int (*send)(void *, const uint8_t *, size_t);
    uint64_t (*ticks_ms)(void *);
    int (*wait)(void *, int, uint32_t);
    void *io;
    uint64_t start;
    uint64_t step;
    uint32_t step_ms;
    uint32_t total_ms;
} nova_tls_io;

void nova_tls_wipe(void *ptr, size_t len);
int nova_tls_configure(WOLFSSL_CTX *ctx);
int nova_tls_configure_client(WOLFSSL_CTX *ctx);
void nova_tls_attach(WOLFSSL *ssl, nova_tls_io *io);
int nova_tls_deadline(const nova_tls_io *io);
int nova_tls_wait(nova_tls_io *io, WOLFSSL *ssl, int ret);

#endif
