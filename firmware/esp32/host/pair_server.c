#define _POSIX_C_SOURCE 200809L
#include "nova/pair_tls.h"
#include "cJSON.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#include <wolfssl/ssl.h>

static size_t allocs;
static size_t fail_at;
static size_t live;
static int did_fail;

static void *tracked_malloc(size_t size)
{
    void *p;
    allocs++;
    if (fail_at && allocs == fail_at) {
        did_fail = 1;
        return NULL;
    }
    p = malloc(size);
    if (p) {
        live++;
    }
    return p;
}

static void tracked_free(void *p)
{
    if (p) {
        if (!live) {
            abort();
        }
        live--;
        free(p);
    }
}

static void *tracked_realloc(void *p, size_t size)
{
    if (!p) {
        return tracked_malloc(size);
    }
    if (!size) {
        tracked_free(p);
        return NULL;
    }
    allocs++;
    if (fail_at && allocs == fail_at) {
        did_fail = 1;
        return NULL;
    }
    return realloc(p, size);
}

typedef struct {
    int fd;
    int fail_commit;
    int expire_at_commit;
    int block_after_commit;
    int block_send;
    uint64_t clock_offset;
} socket_io;

void nova_pair_test_commit_ready(void *ctx)
{
    socket_io *io = ctx;
    if (io->expire_at_commit) {
        io->clock_offset = 10000;
    }
}

static int recv_data(void *ctx, uint8_t *buf, size_t len)
{
    socket_io *io = ctx;
    ssize_t n = recv(io->fd, buf, len, 0);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_IO_WANT;
    }
    return n < 0 ? NOVA_IO_ERROR : (int)n;
}

static int send_data(void *ctx, const uint8_t *buf, size_t len)
{
    socket_io *io = ctx;
    if (io->block_send) {
        return NOVA_IO_ERROR;
    }
    ssize_t n = send(io->fd, buf, len, MSG_NOSIGNAL);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_IO_WANT;
    }
    return n < 0 ? NOVA_IO_ERROR : (int)n;
}

static int64_t now(void *ctx)
{
    (void)ctx;
    return (int64_t)time(NULL);
}

static uint64_t ticks(void *ctx)
{
    struct timespec ts;
    socket_io *io = ctx;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000 + (uint64_t)ts.tv_nsec / 1000000 + io->clock_offset;
}

static int wait_ready(void *ctx, int writing, uint32_t ms)
{
    socket_io *io = ctx;
    struct pollfd p = {io->fd, writing ? POLLOUT : POLLIN, 0};
    int ret = poll(&p, 1, (int)ms);
    return ret < 0 && errno != EINTR ? -1 : 0;
}

static int commit(void *ctx, const nova_bundle *result)
{
    socket_io *io = ctx;
    if (io->fail_commit) {
        return -1;
    }
    printf("commit|%s|%zu", result->node_id, result->core_addrs_count);
    for (size_t i = 0; i < result->core_addrs_count; i++) {
        printf("|%s", result->core_addrs[i]);
    }
    putchar('|');
    for (size_t i = 0; i < result->ca_cert_len; i++) {
        printf("%02x", result->ca_cert[i]);
    }
    putchar('|');
    for (size_t i = 0; i < result->client_cert_len; i++) {
        printf("%02x", result->client_cert[i]);
    }
    putchar('\n');
    fflush(stdout);
    if (io->block_after_commit) {
        io->block_send = 1;
    }
    return 0;
}

int main(int argc, char **argv)
{
    struct sockaddr_in addr = {0};
    socklen_t addr_len = sizeof(addr);
    int listener = -1;
    int client = -1;
    int status = 1;
    int flags;
    int ret;
    WC_RNG rng;
    uint8_t *key = malloc(NOVA_IDENTITY_KEY_DER_MAX);
    size_t key_len;
    char fp[97];
    cJSON_Hooks hooks = {tracked_malloc, tracked_free};
    int allocation = argc > 1 && strncmp(argv[1], "allocation:", 11) == 0;
    if (!key || wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) != 0 ||
        wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&rng) != 0) {
        free(key);
        return 1;
    }
    if (nova_identity_generate(&rng, key, NOVA_IDENTITY_KEY_DER_MAX, &key_len) ||
        nova_identity_fingerprint(key, key_len, fp)) {
        goto done;
    }
    listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) {
        goto done;
    }
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) || listen(listener, 1) ||
        getsockname(listener, (struct sockaddr *)&addr, &addr_len)) {
        goto done;
    }
    printf("%u|%s\n", ntohs(addr.sin_port), fp);
    fflush(stdout);
    client = accept(listener, NULL, NULL);
    if (client < 0) {
        goto done;
    }
    flags = fcntl(client, F_GETFL, 0);
    if (flags < 0 || fcntl(client, F_SETFL, flags | O_NONBLOCK)) {
        goto done;
    }
    cJSON_InitHooks(&hooks);
    if (allocation) {
        fail_at = (size_t)strtoull(argv[1] + 11, NULL, 10);
        allocs = 0;
    }
    socket_io socket_ctx = {0};
    socket_ctx.fd = client;
    socket_ctx.fail_commit = argc > 1 && strcmp(argv[1], "storage") == 0;
    socket_ctx.expire_at_commit = argc > 1 && strcmp(argv[1], "expire_commit") == 0;
    socket_ctx.block_after_commit = argc > 1 && strcmp(argv[1], "unacknowledged") == 0;
    nova_pair_io io = {recv_data, send_data, now, ticks, wait_ready, commit, &socket_ctx};
    nova_pairing_config cfg = {"esp-test", "linux", "test", key, key_len, &rng};
    if (argc > 1 && strcmp(argv[1], "bad_config") == 0) {
        cfg.name = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklm";
    }
    if (argc > 1 && strcmp(argv[1], "bound") == 0) {
        ret = nova_pair_serve_bound(&cfg, "core-fingerprint", "cert-fingerprint", &io);
    } else {
        ret = nova_pair_serve(&cfg, &io);
    }
    printf("result|%d\n", ret);
    fflush(stdout);
    status = 0;
done:
    if (client >= 0) {
        close(client);
    }
    if (listener >= 0) {
        close(listener);
    }
    fail_at = 0;
    cJSON_InitHooks(NULL);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    if (allocation) {
        printf("allocation|%d|%zu|%zu\n", did_fail, allocs, live);
        fflush(stdout);
    }
    if (live != 0) {
        status = 1;
    }
    for (size_t i = 0; i < NOVA_IDENTITY_KEY_DER_MAX; i++) {
        ((volatile uint8_t *)key)[i] = 0;
    }
    free(key);
    return status;
}
