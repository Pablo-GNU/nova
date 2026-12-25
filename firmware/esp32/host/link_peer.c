#define _POSIX_C_SOURCE 200809L
#include "nova/identity.h"
#include "nova/parse.h"
#include "nova/proto.h"
#include "nova/link.h"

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

typedef struct {
    socket_io socket;
    WC_RNG rng;
    nova_link_credentials credentials;
    uint16_t port;
} context;

static int credentials(void *ctx, nova_link_credentials *out)
{
    *out = ((context *)ctx)->credentials;
    return 0;
}

static void release_credentials(void *ctx, nova_link_credentials *out)
{
    (void)ctx;
    (void)out;
}

static int open_socket(void *ctx, const char *host, uint32_t timeout, nova_session_io *out)
{
    context *c = ctx;
    struct sockaddr_in addr = {0};
    struct pollfd p;
    int error = 0;
    socklen_t len = sizeof(error);
    uint64_t start = ticks(NULL);
    (void)host;
    puts("attempt");
    fflush(stdout);
    addr.sin_family = AF_INET;
    addr.sin_port = htons(c->port);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    if (fcntl(fd, F_SETFL, O_NONBLOCK) < 0) {
        close(fd);
        return -1;
    }
    int result = connect(fd, (struct sockaddr *)&addr, sizeof(addr));
    if (result < 0 && errno != EINPROGRESS) {
        close(fd);
        return -1;
    }
    p = (struct pollfd){fd, POLLOUT, 0};
    while (result < 0) {
        uint64_t elapsed = ticks(NULL) - start;
        if (elapsed >= timeout) {
            close(fd);
            return -1;
        }
        result = poll(&p, 1, (int)(timeout - elapsed));
        if (result < 0 && errno == EINTR) {
            continue;
        }
        if (result <= 0 || getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &len) || error) {
            close(fd);
            return -1;
        }
    }
    c->socket.fd = fd;
    *out = (nova_session_io){recv_data, send_data, now, ticks, wait_ready, &c->socket};
    return 0;
}

static void close_socket(void *ctx, nova_session_io *io)
{
    context *c = ctx;
    (void)io;
    close(c->socket.fd);
    c->socket.fd = -1;
}

static int clock_valid(void *ctx)
{
    (void)ctx;
    return 1;
}

static int random_bytes(void *ctx, uint8_t *out, size_t len)
{
    return wc_RNG_GenerateBlock(&((context *)ctx)->rng, out, (word32)len);
}

static void idle(void *ctx, uint32_t ms)
{
    struct pollfd p = {STDIN_FILENO, POLLIN, 0};
    (void)ctx;
    (void)poll(&p, 1, (int)ms);
}

int main(void)
{
    uint8_t key[NOVA_IDENTITY_KEY_DER_MAX];
    uint8_t csr[NOVA_IDENTITY_CSR_DER_MAX];
    uint8_t ca[8192];
    uint8_t cert[8192];
    char line[40000];
    char fp[NOVA_FINGERPRINT_SIZE];
    size_t key_len = 0, csr_len = 0, ca_len = 0, cert_len = 0;
    context c = {0};
    nova_link *link = NULL;
    int rng_ready = 0;
    int status = 1;
    int previous_state = -1;
    int previous_reason = -1;
    if (wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&c.rng) != 0) {
        goto done;
    }
    rng_ready = 1;
    if (nova_identity_generate(&c.rng, key, sizeof(key), &key_len) ||
        nova_identity_csr(&c.rng, key, key_len, csr, sizeof(csr), &csr_len) ||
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
    c.port = (uint16_t)strtoul(port, NULL, 10);
    c.credentials.node_id = "esp-test";
    c.credentials.not_before = 0;
    c.credentials.not_after = INT64_MAX;
    c.credentials.session = (nova_session_config){"127.0.0.1", ca, ca_len, cert, cert_len,
        key, key_len, 10000, 20000, 65536, NULL};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket,
        clock_valid, now, ticks, random_bytes, idle, NULL, &c};
    link = nova_link_new(&cfg);
    if (!link) {
        goto done;
    }
    nova_link_set_network(link, 1);
    for (;;) {
        struct pollfd p = {STDIN_FILENO, POLLIN, 0};
        nova_link_reason reason;
        if (nova_link_step(link, 100)) {
            goto done;
        }
        int state = nova_link_status(link, &reason, NULL, NULL);
        if (state != previous_state || (int)reason != previous_reason) {
            printf("state %d reason %d\n", state, reason);
            fflush(stdout);
            previous_state = state;
            previous_reason = reason;
        }
        if (poll(&p, 1, 0) > 0 && (p.revents & (POLLIN | POLLHUP))) {
            if (!fgets(line, sizeof(line), stdin) || !strcmp(line, "quit\n")) {
                status = 0;
                break;
            }
            if (!strncmp(line, "cert|", 5)) {
                uint8_t replacement[sizeof(cert)];
                size_t len = 0;
                line[strcspn(line, "\n")] = '\0';
                if (unhex(line + 5, replacement, sizeof(replacement), &len)) {
                    goto done;
                }
                memcpy(cert, replacement, len);
                c.credentials.session.cert_len = len;
            }
        }
    }
done:
    nova_link_free(link);
    if (rng_ready) {
        wc_FreeRng(&c.rng);
    }
    wipe(key, sizeof(key));
    wolfSSL_Cleanup();
    return status;
}
