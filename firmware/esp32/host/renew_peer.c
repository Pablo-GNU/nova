#define _GNU_SOURCE
#include "nova/identity.h"
#include "nova/parse.h"
#include "nova/proto.h"
#include "nova/link.h"
#include "nova/renewer.h"
#include "cJSON.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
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
    nova_renewer *renewer;
    nova_bundle cached;
    const char *dir;
    int slot;
    int flight;
    int cut_after_bound;
    int report_attempt;
} context;

static int credentials(void *ctx, nova_link_credentials *out)
{
    context *c = ctx;
    nova_renewer_credentials selected;
    if (nova_renewer_dial(c->renewer, now(NULL), &selected) != 1) {
        puts("failed dial credentials");
        fflush(stdout);
        return -1;
    }
    const nova_bundle *b = selected.bundle;
    c->slot = selected.slot;
    if (c->report_attempt) {
        printf("attempt %s\n", c->slot == NOVA_RENEWER_PENDING ? "pending" : "bound");
        fflush(stdout);
    }
    c->credentials.session.ca_der = b->ca_cert;
    c->credentials.session.ca_len = b->ca_cert_len;
    c->credentials.session.cert_der = b->client_cert;
    c->credentials.session.cert_len = b->client_cert_len;
    c->credentials.not_after = selected.not_after;
    *out = c->credentials;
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


static int path_for(context *c, int slot, const char *suffix, char *out, size_t cap)
{
    int n = snprintf(out, cap, "%s/%s%s", c->dir, slot ? "PENDING" : "BOUND", suffix);
    return n < 0 || (size_t)n >= cap ? -1 : 0;
}

static int load_record(void *ctx, int slot, const nova_bundle **out)
{
    context *c = ctx;
    char path[4096];
    uint32_t sizes[4];
    nova_bundle_free(&c->cached);
    *out = NULL;
    if (path_for(c, slot, "", path, sizeof(path))) {
        return -1;
    }
    FILE *f = fopen(path, "rb");
    if (!f) {
        return errno == ENOENT ? 0 : -1;
    }
    if (fread(sizes, sizeof(sizes), 1, f) != 1 || sizes[0] > 128 ||
        sizes[1] > 255 || sizes[2] > 8192 || sizes[3] > 8192 ||
        !sizes[0] || !sizes[1] || !sizes[2] || !sizes[3]) {
        fclose(f);
        return -1;
    }
    nova_bundle *b = &c->cached;
    b->node_id = calloc(sizes[0] + 1, 1);
    b->core_addrs = calloc(1, sizeof(char *));
    b->core_addrs_count = 1;
    if (b->core_addrs) {
        b->core_addrs[0] = calloc(sizes[1] + 1, 1);
    }
    b->ca_cert = malloc(sizes[2]);
    b->client_cert = malloc(sizes[3]);
    b->ca_cert_len = sizes[2];
    b->client_cert_len = sizes[3];
    if (!b->node_id || !b->core_addrs || !b->core_addrs[0] ||
        !b->ca_cert || !b->client_cert ||
        fread(b->node_id, sizes[0], 1, f) != 1 ||
        fread(b->core_addrs[0], sizes[1], 1, f) != 1 ||
        fread(b->ca_cert, sizes[2], 1, f) != 1 ||
        fread(b->client_cert, sizes[3], 1, f) != 1 || fgetc(f) != EOF) {
        fclose(f);
        nova_bundle_free(b);
        return -1;
    }
    fclose(f);
    *out = b;
    return 1;
}

static int save_record(void *ctx, int slot, const nova_bundle *b)
{
    context *c = ctx;
    char path[4096], temp[4096];
    if (b->core_addrs_count != 1 || path_for(c, slot, "", path, sizeof(path)) ||
        path_for(c, slot, ".tmp", temp, sizeof(temp))) {
        return -1;
    }
    uint32_t sizes[4] = {(uint32_t)strlen(b->node_id),
        (uint32_t)strlen(b->core_addrs[0]), (uint32_t)b->ca_cert_len,
        (uint32_t)b->client_cert_len};
    int fd = open(temp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) {
        return -1;
    }
    FILE *f = fdopen(fd, "wb");
    if (!f) {
        close(fd);
        return -1;
    }
    int failed = fwrite(sizes, sizeof(sizes), 1, f) != 1 ||
        fwrite(b->node_id, sizes[0], 1, f) != 1 ||
        fwrite(b->core_addrs[0], sizes[1], 1, f) != 1 ||
        fwrite(b->ca_cert, sizes[2], 1, f) != 1 ||
        fwrite(b->client_cert, sizes[3], 1, f) != 1 || fflush(f) || fsync(fd);
    if (fclose(f)) {
        failed = 1;
    }
    if (failed || rename(temp, path)) {
        return -1;
    }
    if (slot == NOVA_RENEWER_BOUND && c->cut_after_bound) {
        puts("bound replaced");
        fflush(stdout);
        _exit(86);
    }
    return 0;
}

static int erase_record(void *ctx, int slot)
{
    context *c = ctx;
    char path[4096];
    if (path_for(c, slot, "", path, sizeof(path))) {
        return -1;
    }
    return unlink(path) && errno != ENOENT ? -1 : 0;
}

static uint64_t monotonic(void *ctx)
{
    return ticks(ctx) / 1000;
}

static void message(void *ctx, nova_ws_type type, const uint8_t *data, size_t len)
{
    context *c = ctx;
    if (type != NOVA_WS_TEXT || !c->flight) {
        return;
    }
    if (len < 65536 && !memmem(data, len, "\"cert.renew.result\"", 19)) {
        return;
    }
    int result = nova_renewer_reply(c->renewer, (const char *)data, len, now(NULL));
    if (result == NOVA_RENEWER_IGNORED) {
        return;
    }
    c->flight = 0;
    int rate_limited = 0;
    if (result == NOVA_RENEWER_FAILED) {
        cJSON *root = cJSON_ParseWithLength((const char *)data, len);
        const cJSON *payload = cJSON_GetObjectItemCaseSensitive(root, "payload");
        const cJSON *reason = cJSON_GetObjectItemCaseSensitive(payload, "reason");
        rate_limited = cJSON_IsString(reason) && !strcmp(reason->valuestring, "rate_limited");
        cJSON_Delete(root);
    }
    printf("reply size %zu\n", len);
    puts(result == NOVA_RENEWER_STORED ? "stored" :
        result == NOVA_RENEWER_INVALID ? "invalid" :
        rate_limited ? "refused rate_limited" : "failed");
    fflush(stdout);
}

int main(int argc, char **argv)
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
    int poll_now = 0;
    int reuse = argc >= 3 && !strcmp(argv[2], "--reuse");
    if ((argc != 2 && !reuse) || argc > 4 ||
        (argc == 4 && strcmp(argv[3], "--cut-after-bound"))) {
        return 1;
    }
    c.dir = argv[1];
    if (wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&c.rng) != 0) {
        goto done;
    }
    rng_ready = 1;
    char key_path[4096];
    snprintf(key_path, sizeof(key_path), "%s/KEY", c.dir);
    if (reuse) {
        int fd = open(key_path, O_RDONLY);
        struct stat st;
        if (fd < 0) {
            goto done;
        }
        if (fstat(fd, &st) || !S_ISREG(st.st_mode) || (st.st_mode & 0777) != 0600 ||
            st.st_size <= 0 || (uint64_t)st.st_size > sizeof(key)) {
            close(fd);
            goto done;
        }
        FILE *file = fdopen(fd, "rb");
        if (!file) {
            close(fd);
            goto done;
        }
        key_len = (size_t)st.st_size;
        int failed = fread(key, 1, key_len, file) != key_len;
        if (fclose(file) || failed) {
            goto done;
        }
    } else {
        if (nova_identity_generate(&c.rng, key, sizeof(key), &key_len)) {
            goto done;
        }
        int fd = open(key_path, O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd < 0) {
            goto done;
        }
        FILE *file = fdopen(fd, "wb");
        if (!file) {
            close(fd);
            goto done;
        }
        int failed = fwrite(key, 1, key_len, file) != key_len || fflush(file) || fsync(fd);
        if (fclose(file) || failed) {
            goto done;
        }
    }
    if (nova_identity_fingerprint(key, key_len, fp)) {
        goto done;
    }
    if (!reuse && nova_identity_csr(&c.rng, key, key_len, csr, sizeof(csr), &csr_len)) {
        goto done;
    }
    if (!reuse) {
        char identity_path[4096];
        snprintf(identity_path, sizeof(identity_path), "%s/identity", c.dir);
        FILE *identity = fopen(identity_path, "w");
        if (!identity) {
            goto done;
        }
        fprintf(identity, "%s|", fp);
        for (size_t i = 0; i < csr_len; i++) {
            fprintf(identity, "%02x", csr[i]);
        }
        if (fclose(identity)) {
            goto done;
        }
        puts("identity");
        fflush(stdout);
    }
    char bootstrap_path[4096];
    snprintf(bootstrap_path, sizeof(bootstrap_path), "%s/bootstrap", c.dir);
    FILE *bootstrap = NULL;
    while (!bootstrap) {
        bootstrap = fopen(bootstrap_path, "r");
        if (!bootstrap && errno != ENOENT) {
            goto done;
        }
        if (!bootstrap) {
            struct timespec delay = {0, 10000000};
            nanosleep(&delay, NULL);
        }
    }
    if (!fgets(line, sizeof(line), bootstrap)) {
        fclose(bootstrap);
        goto done;
    }
    fclose(bootstrap);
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
    char address[64];
    snprintf(address, sizeof(address), "127.0.0.1:%u", c.port);
    char *addresses[] = {address};
    nova_bundle initial = {"esp-test", addresses, 1, ca, ca_len, cert, cert_len};
    if (!reuse && save_record(&c, NOVA_RENEWER_BOUND, &initial)) {
        goto done;
    }
    c.cut_after_bound = argc == 4;
    nova_renewer_config renewal_cfg = {&c, load_record, save_record, erase_record,
        &c.rng, key, key_len, fp, now, monotonic, NULL, NULL, NULL};
    c.renewer = nova_renewer_new(&renewal_cfg);
    if (!c.renewer) {
        goto done;
    }
    c.credentials.node_id = "esp-test";
    c.credentials.not_before = 0;
    c.credentials.not_after = INT64_MAX;
    c.credentials.session = (nova_session_config){"127.0.0.1", ca, ca_len, cert, cert_len,
        key, key_len, 10000, 20000, 163840, NULL};
    nova_link_config cfg = {credentials, release_credentials, open_socket, close_socket,
        clock_valid, now, ticks, random_bytes, idle, message, &c};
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
        if (state == NOVA_LINK_CONNECTED && previous_state != NOVA_LINK_CONNECTED) {
            poll_now = 1;
            printf("connected %s\n", c.slot == NOVA_RENEWER_PENDING ? "pending" : "bound");
            int promoted = nova_renewer_accepted(c.renewer);
            if (promoted == 1) {
                puts("promoted");
            } else if (promoted < 0) {
                puts("failed");
            }
            fflush(stdout);
        }
        if (state != NOVA_LINK_CONNECTED && previous_state == NOVA_LINK_CONNECTED) {
            nova_renewer_disconnected(c.renewer, now(NULL));
            c.flight = 0;
        }
        if (state == NOVA_LINK_WAITING && reason == NOVA_LINK_REASON_REFUSED &&
            (state != previous_state || (int)reason != previous_reason)) {
            if (nova_renewer_refused(c.renewer, now(NULL)) == 1) {
                puts("refused");
                fflush(stdout);
                c.report_attempt = 1;
                nova_link_retry(link);
            }
        }
        previous_state = state;
        previous_reason = reason;
        if (poll(&p, 1, 0) > 0 && (p.revents & (POLLIN | POLLHUP))) {
            if (!fgets(line, sizeof(line), stdin) || !strcmp(line, "quit\n")) {
                status = 0;
                break;
            }
            if (!strcmp(line, "drop\n")) {
                nova_link_set_network(link, 0);
                if (nova_link_step(link, 0)) {
                    goto done;
                }
                nova_renewer_disconnected(c.renewer, now(NULL));
                c.flight = 0;
                previous_state = NOVA_LINK_NETWORK_DOWN;
                nova_link_set_network(link, 1);
            } else if (!strcmp(line, "force\n")) {
                nova_renewer_force(c.renewer);
                poll_now = 1;
            }

        }
        if (state == NOVA_LINK_CONNECTED && !c.flight && poll_now) {
            poll_now = 0;
            char request[2 * NOVA_IDENTITY_CSR_DER_MAX + 512];
            nova_env_t env = {0};
            env.now_ms = (uint64_t)now(NULL) * 1000;
            env.node = "esp-test";
            if (random_bytes(&c, env.random, sizeof(env.random))) {
                goto done;
            }
            int length = nova_renewer_poll(c.renewer, nova_link_accepted_minor(link),
                now(NULL), &env, request, sizeof(request));
            if (length < 0) {
                puts("failed");
                fflush(stdout);
            } else if (length > 0) {
                if (nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)request,
                    (size_t)length)) {
                    nova_renewer_disconnected(c.renewer, now(NULL));
                } else {
                    nova_renewer_sent(c.renewer, now(NULL));
                    c.flight = 1;
                    puts("requested");
                    fflush(stdout);
                }
            }
        }
    }
done:
    nova_link_free(link);
    nova_renewer_free(c.renewer);
    nova_bundle_free(&c.cached);
    if (rng_ready) {
        wc_FreeRng(&c.rng);
    }
    wipe(key, sizeof(key));
    wolfSSL_Cleanup();
    return status;
}
