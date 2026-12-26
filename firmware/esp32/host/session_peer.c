#define _POSIX_C_SOURCE 200809L
#include "nova/identity.h"
#include "nova/parse.h"
#include "nova/proto.h"
#include "nova/session_tls.h"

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

typedef struct {
    int fd;
} socket_io;

static int recv_data(void *ctx, uint8_t *buf, size_t len)
{
    socket_io *io = ctx;
    ssize_t n = recv(io->fd, buf, len, 0);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_SESSION_IO_WANT;
    }
    return n < 0 ? NOVA_SESSION_IO_ERROR : (int)n;
}

static int send_data(void *ctx, const uint8_t *buf, size_t len)
{
    socket_io *io = ctx;
    ssize_t n = send(io->fd, buf, len, MSG_NOSIGNAL);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_SESSION_IO_WANT;
    }
    return n < 0 ? NOVA_SESSION_IO_ERROR : (int)n;
}

static int64_t now(void *ctx)
{
    (void)ctx;
    return (int64_t)time(NULL);
}

static uint64_t ticks(void *ctx)
{
    struct timespec ts;
    (void)ctx;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000 + (uint64_t)ts.tv_nsec / 1000000;
}

static int wait_ready(void *ctx, int writing, uint32_t ms)
{
    socket_io *io = ctx;
    struct pollfd p = {io->fd, writing ? POLLOUT : POLLIN, 0};
    int ret = poll(&p, 1, (int)ms);
    return ret < 0 && errno != EINTR ? -1 : 0;
}

static int unhex(char *text, uint8_t *out, size_t cap, size_t *len)
{
    size_t n = strlen(text);
    if ((n & 1) || n / 2 > cap) {
        return -1;
    }
    for (size_t i = 0; i < n / 2; i++) {
        unsigned v;
        if (sscanf(text + i * 2, "%2x", &v) != 1) {
            return -1;
        }
        out[i] = (uint8_t)v;
    }
    *len = n / 2;
    return 0;
}

static void wipe(void *ptr, size_t len)
{
    volatile uint8_t *p = ptr;
    while (len--) {
        *p++ = 0;
    }
}

int main(void)
{
    uint8_t key[NOVA_IDENTITY_KEY_DER_MAX];
    uint8_t csr[NOVA_IDENTITY_CSR_DER_MAX];
    uint8_t ca[8192];
    uint8_t cert[8192];
    char line[40000];
    char fp[NOVA_FINGERPRINT_SIZE];
    char hello[1024];
    size_t key_len = 0;
    size_t csr_len = 0;
    size_t ca_len = 0;
    size_t cert_len = 0;
    int status = 1;
    int error = 0;
    int fd = -1;
    int rng_ready = 0;
    WC_RNG rng;
    nova_session *session = NULL;
    socket_io io = {-1};
    nova_session_io ops = {recv_data, send_data, now, ticks, wait_ready, &io};
    if (wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&rng) != 0) {
        goto done;
    }
    rng_ready = 1;
    if (nova_identity_generate(&rng, key, sizeof(key), &key_len) ||
        nova_identity_csr(&rng, key, key_len, csr, sizeof(csr), &csr_len) ||
        nova_identity_fingerprint(key, key_len, fp)) {
        goto done;
    }
    printf("%s|", fp);
    for (size_t i = 0; i < csr_len; i++) {
        printf("%02x", csr[i]);
    }
    putchar('\n');
    fflush(stdout);
    if (!fgets(line, sizeof(line), stdin)) {
        goto done;
    }
    char *port = strtok(line, "|");
    char *ca_text = strtok(NULL, "|");
    char *cert_text = strtok(NULL, "|");
    char *mode = strtok(NULL, "\n");
    if (!port || !ca_text || !cert_text || !mode ||
        unhex(ca_text, ca, sizeof(ca), &ca_len) ||
        unhex(cert_text, cert, sizeof(cert), &cert_len)) {
        goto done;
    }
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_port = htons((uint16_t)strtoul(port, NULL, 10));
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0 || connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0 ||
        fcntl(fd, F_SETFL, O_NONBLOCK) < 0) {
        goto done;
    }
    io.fd = fd;
    nova_session_config cfg = {"127.0.0.1", ca, ca_len, cert, cert_len,
        key, key_len, 10000, 20000, 65536, NULL, NULL, 0};
    session = nova_session_open(&cfg, &ops, &error);
    if (!session) {
        if (!strcmp(mode, "wrong") &&
            (error == NOVA_SESSION_TLS || error == NOVA_SESSION_TRANSPORT)) {
            puts("refused");
            status = 0;
        } else {
            fprintf(stderr, "session open failed: %d\n", error);
        }
        goto done;
    }
    if (strcmp(mode, "good")) {
        fputs("wrong CA unexpectedly accepted\n", stderr);
        goto done;
    }
    nova_env_t env = {(uint64_t)time(NULL) * 1000, {0}, "esp-test", NULL};
    if (wc_RNG_GenerateBlock(&rng, env.random, sizeof(env.random)) != 0) {
        goto done;
    }
    int n = nova_build_hello(hello, sizeof(hello), &env, "test", 13);
    if (n < 0 || nova_session_send(session, NOVA_WS_TEXT, (uint8_t *)hello, (size_t)n)) {
        goto done;
    }
    uint64_t start = ticks(&io);
    while (ticks(&io) - start < 10000) {
        nova_ws_message message;
        int result = nova_session_poll(session, 1000, &message);
        if (result < 0) {
            fprintf(stderr, "poll failed: %d\n", result);
            goto done;
        }
        if (result == 1 && message.type == NOVA_WS_TEXT && !message.skipped) {
            nova_msg_t parsed;
            if (!nova_parse((const char *)message.data, message.len, &parsed) &&
                parsed.kind == NOVA_MSG_HELLO_ACK) {
                puts("hello_ack");
                status = 0;
                break;
            }
        }
    }
done:
    nova_session_free(session);
    if (fd >= 0) {
        close(fd);
    }
    if (rng_ready) {
        wc_FreeRng(&rng);
    }
    wipe(key, sizeof(key));
    wolfSSL_Cleanup();
    return status;
}
