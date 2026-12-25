#include "nova/pair_tls.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <wolfssl/ssl.h>

static uint64_t ticks;

static int recv_empty(void *io, uint8_t *buf, size_t len)
{
    (void)io;
    (void)buf;
    (void)len;
    return NOVA_IO_WANT;
}

static int send_data(void *io, const uint8_t *buf, size_t len)
{
    (void)io;
    (void)buf;
    return (int)len;
}

static int64_t now(void *io)
{
    (void)io;
    return 0;
}

static uint64_t tick(void *io)
{
    (void)io;
    return ticks;
}

static int wait_ready(void *io, int for_write, uint32_t max_ms)
{
    (void)io;
    (void)for_write;
    ticks += max_ms;
    return 0;
}

static int cancel_wait(void *io, int for_write, uint32_t max_ms)
{
    (void)io;
    (void)for_write;
    (void)max_ms;
    return -1;
}

static int commit(void *io, const nova_bundle *result)
{
    (void)io;
    (void)result;
    return 0;
}

int main(void)
{
    WC_RNG rng;
    uint8_t *key = malloc(NOVA_IDENTITY_KEY_DER_MAX);
    size_t len;
    assert(key != NULL);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    assert(wc_InitRng(&rng) == 0);
    assert(nova_identity_generate(&rng, key, NOVA_IDENTITY_KEY_DER_MAX, &len) == 0);
    nova_pairing_config cfg = {"test", "linux", "test", key, len, &rng};
    nova_pair_io io = {recv_empty, send_data, now, tick, wait_ready, commit, NULL};
    assert(nova_pair_serve(&cfg, &io) == NOVA_PAIR_TIMEOUT);
    ticks = 0;
    io.wait = cancel_wait;
    assert(nova_pair_serve(&cfg, &io) == NOVA_PAIR_CANCELLED);
    assert(nova_pair_serve(NULL, &io) == NOVA_PAIR_PROTOCOL);
    assert(nova_pair_serve(&cfg, NULL) == NOVA_PAIR_PROTOCOL);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    for (size_t i = 0; i < NOVA_IDENTITY_KEY_DER_MAX; i++) {
        ((volatile uint8_t *)key)[i] = 0;
    }
    free(key);
    puts("pair TLS tests passed");
    return 0;
}
