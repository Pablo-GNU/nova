#define _POSIX_C_SOURCE 200809L
#include "nova/identity.h"
#include "nova/parse.h"
#include "nova/proto.h"
#include "nova/link.h"
#include "nova/voice.h"
#include "nova/endpoint.h"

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

#ifdef NOVA_VOICE_PEER_HEAP
typedef union {
    max_align_t alignment;
    size_t size;
} heap_header;

static size_t wolf_live;
static size_t wolf_peak;
static size_t object_sizes[2];
static int object_kind;

void *__real_calloc(size_t count, size_t size);

void *__wrap_calloc(size_t count, size_t size)
{
    void *result = __real_calloc(count, size);
    if (result && object_kind && (!count || size <= SIZE_MAX / count)) {
        object_sizes[object_kind - 1] += count * size;
    }
    return result;
}

static void *tracked_malloc(size_t size)
{
    if (size > SIZE_MAX - sizeof(heap_header)) {
        return NULL;
    }
    heap_header *header = malloc(sizeof(*header) + size);
    if (!header) {
        return NULL;
    }
    header->size = size;
    wolf_live += size;
    if (wolf_live > wolf_peak) {
        wolf_peak = wolf_live;
    }
    return header + 1;
}

static void tracked_free(void *ptr)
{
    if (ptr) {
        heap_header *header = (heap_header *)ptr - 1;
        wolf_live -= header->size;
        free(header);
    }
}

static void *tracked_realloc(void *ptr, size_t size)
{
    if (!ptr) {
        return tracked_malloc(size);
    }
    if (!size) {
        tracked_free(ptr);
        return NULL;
    }
    if (size > SIZE_MAX - sizeof(heap_header)) {
        return NULL;
    }
    heap_header *header = (heap_header *)ptr - 1;
    size_t old = header->size;
    header = realloc(header, sizeof(*header) + size);
    if (!header) {
        return NULL;
    }
    header->size = size;
    wolf_live = wolf_live - old + size;
    if (wolf_live > wolf_peak) {
        wolf_peak = wolf_live;
    }
    return header + 1;
}
#endif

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
    uint32_t id;
    size_t count;
    size_t remaining;
    uint32_t hash;
    int ended;
} playback;

typedef struct {
    socket_io socket;
    WC_RNG rng;
    nova_link_credentials credentials;
    uint16_t port;
    nova_link *link;
    nova_voice *voice;
    nova_endpoint_t endpoint;
    int mic_on;
    uint64_t mic_next;
    uint32_t random_state;
    unsigned blocks;
    size_t mic_count;
    uint32_t mic_hash;
    int silence;
    int active_silence;
    playback streams[2];
    size_t stream_count;
    uint64_t play_next;
    int failed;
    char transcript[NOVA_TEXT_SIZE];
    char reply[NOVA_TEXT_SIZE];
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

static uint32_t hash_samples(uint32_t hash, const int16_t *samples, size_t count)
{
    for (size_t i = 0; i < count; i++) {
        uint16_t value = (uint16_t)samples[i];
        hash = (hash ^ (value & 255)) * 16777619u;
        hash = (hash ^ (value >> 8)) * 16777619u;
    }
    return hash;
}

static int voice_send(void *ctx, int type, const uint8_t *data, size_t len)
{
    context *c = ctx;
    return nova_link_send(c->link, (nova_ws_type)type, data, len);
}

static void voice_mic(void *ctx, int on)
{
    context *c = ctx;
    if (on) {
        nova_endpoint_reset(&c->endpoint);
        c->random_state = 1;
        c->active_silence = c->silence;
        c->blocks = 0;
        c->mic_count = 0;
        c->mic_hash = 2166136261u;
        c->mic_next = ticks(NULL) + 20;
        c->mic_on = 1;
        puts("mic on");
        fflush(stdout);
    } else if (c->mic_on) {
        c->mic_on = 0;
        printf("mic %zu %u\n", c->mic_count, c->mic_hash);
        fflush(stdout);
    }
}

static void play_start(void *ctx, uint32_t stream)
{
    context *c = ctx;
    if (c->stream_count == 2) {
        c->failed = 1;
        return;
    }
    playback *p = &c->streams[c->stream_count++];
    *p = (playback){.id = stream, .hash = 2166136261u};
    if (c->stream_count == 1) {
        c->play_next = ticks(NULL) + 20;
    }
}

static void play_samples(void *ctx, const int16_t *samples, size_t count)
{
    context *c = ctx;
    if (!c->stream_count) {
        c->failed = 1;
        return;
    }
    playback *p = &c->streams[c->stream_count - 1];
    p->count += count;
    p->remaining += count;
    p->hash = hash_samples(p->hash, samples, count);
}

static void play_end(void *ctx)
{
    context *c = ctx;
    if (!c->stream_count) {
        c->failed = 1;
        return;
    }
    c->streams[c->stream_count - 1].ended = 1;
}

static void play_stop(void *ctx)
{
    context *c = ctx;
    for (size_t i = 0; i < c->stream_count; i++) {
        playback *p = &c->streams[i];
        printf("stop %u %zu\n", p->id, p->count - p->remaining);
    }
    fflush(stdout);
    c->stream_count = 0;
}

static void changed(void *ctx)
{
    context *c = ctx;
    const nova_voice_info *info = nova_voice_status(c->voice);
    printf("voice %d %d\n", info->state, info->reason);
    fflush(stdout);
}

static uint64_t voice_now(void *ctx)
{
    (void)ctx;
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts)) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000 + (uint64_t)ts.tv_nsec / 1000000;
}

static void message(void *ctx, nova_ws_type type, const uint8_t *data, size_t len)
{
    context *c = ctx;
    nova_msg_t parsed;
    if (type == NOVA_WS_TEXT && !nova_parse((const char *)data, len, &parsed) &&
        parsed.kind == NOVA_MSG_SPEAK_START) {
        printf("speak %u %llu\n", parsed.data.speak_start.stream_id,
            (unsigned long long)parsed.data.speak_start.turn_id);
    }
    nova_voice_message(c->voice, type, data, len);
    const nova_voice_info *info = nova_voice_status(c->voice);
    if (strcmp(c->transcript, info->transcript)) {
        nova_link_reply_ok(c->link);
        snprintf(c->transcript, sizeof(c->transcript), "%s", info->transcript);
        if (c->transcript[0]) {
            printf("transcript %s\n", c->transcript);
        }
    }
    if (strcmp(c->reply, info->reply)) {
        nova_link_reply_ok(c->link);
        snprintf(c->reply, sizeof(c->reply), "%s", info->reply);
        if (c->reply[0]) {
            printf("reply %s\n", c->reply);
        }
    }
    fflush(stdout);
}

static int noise(context *c)
{
    c->random_state = c->random_state * 1664525u + 1013904223u;
    return (int)(c->random_state >> 16) - 32768;
}

static void audio_step(context *c)
{
    static const int envelope[] = {100, 80, 55, 30, 55, 85, 100, 70, 40, 65};
    uint64_t current = ticks(NULL);
    if (c->mic_on && current >= c->mic_next) {
        int16_t samples[320];
        c->mic_next += 20;
        for (size_t i = 0; i < 320; i++) {
            int value = noise(c) * 25 / 32768;
            if (!c->active_silence && c->blocks < 75) {
                value += (int)((int64_t)noise(c) * 240 * envelope[c->blocks % 10] /
                    3276800);
            }
            samples[i] = (int16_t)value;
        }
        c->blocks++;
        c->mic_count += 320;
        c->mic_hash = hash_samples(c->mic_hash, samples, 320);
        nova_voice_mic(c->voice, samples, 320);
        if (c->mic_count == 8000) {
            puts("mic 500ms");
            fflush(stdout);
        }
        nova_endpoint_result result = nova_endpoint_feed(&c->endpoint, samples, 320);
        if (result != NOVA_ENDPOINT_CONTINUE) {
            nova_voice_end(c->voice, result == NOVA_ENDPOINT_HEARD);
        }
    }
    if (c->stream_count && current >= c->play_next) {
        playback *p = &c->streams[0];
        c->play_next = current + 20;
        size_t before = p->count - p->remaining;
        p->remaining -= p->remaining < 320 ? p->remaining : 320;
        size_t after = p->count - p->remaining;
        if (before < 8000 && after >= 8000) {
            printf("progress %u %zu\n", p->id, after);
            fflush(stdout);
        }
    }
    if (c->stream_count && c->streams[0].ended && !c->streams[0].remaining) {
        playback p = c->streams[0];
        c->stream_count--;
        c->streams[0] = c->streams[1];
        printf("play %u %zu %u\n", p.id, p.count, p.hash);
        fflush(stdout);
        nova_voice_played(c->voice, p.id, 1);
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
    size_t key_len = 0, csr_len = 0, ca_len = 0, cert_len = 0;
    context c = {0};
    nova_link *link = NULL;
    int rng_ready = 0;
    int status = 1;
    int previous_state = -1;
    int previous_reason = -1;
    int was_connected = 0;
    setvbuf(stdin, NULL, _IONBF, 0);
#ifdef NOVA_VOICE_PEER_HEAP
    if (wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) != 0) {
        goto done;
    }
#endif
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
        clock_valid, now, ticks, random_bytes, idle, message, &c};
#ifdef NOVA_VOICE_PEER_HEAP
    object_kind = 1;
#endif
    link = nova_link_new(&cfg);
#ifdef NOVA_VOICE_PEER_HEAP
    object_kind = 0;
#endif
    if (!link) {
        goto done;
    }
    c.link = link;
    nova_voice_config voice_cfg = {voice_send, voice_mic, play_start, play_samples, play_end,
        play_stop, changed, voice_now, ticks, random_bytes, &c, "esp-test"};
#ifdef NOVA_VOICE_PEER_HEAP
    object_kind = 2;
#endif
    c.voice = nova_voice_new(&voice_cfg);
#ifdef NOVA_VOICE_PEER_HEAP
    object_kind = 0;
#endif
    if (!c.voice) {
        goto done;
    }
    nova_link_set_network(link, 1);
    for (;;) {
        struct pollfd p = {STDIN_FILENO, POLLIN, 0};
        nova_link_reason reason;
        if (nova_link_step(link, 10)) {
            goto done;
        }
        int state = nova_link_status(link, &reason, NULL, NULL);
        int connected = state == NOVA_LINK_CONNECTED;
        if (connected != was_connected) {
            nova_voice_connected(c.voice, connected);
            was_connected = connected;
        }
        nova_voice_tick(c.voice);
        audio_step(&c);
        if (c.failed) {
            goto done;
        }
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
            if (!strcmp(line, "press\n")) {
                nova_voice_press(c.voice);
            }
            if (!strcmp(line, "mic silence\n")) {
                c.silence = 1;
            }
            if (!strcmp(line, "mic speech\n")) {
                c.silence = 0;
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
    nova_voice_free(c.voice);
    nova_link_free(link);
    if (rng_ready) {
        wc_FreeRng(&c.rng);
    }
    wipe(key, sizeof(key));
    wolfSSL_Cleanup();
#ifdef NOVA_VOICE_PEER_HEAP
    fprintf(stderr, "voice peer heap: wolfSSL peak %zu bytes, link %zu bytes, voice %zu bytes\n",
        wolf_peak, object_sizes[0], object_sizes[1]);
#endif
    return status;
}
