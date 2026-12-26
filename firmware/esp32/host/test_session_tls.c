#include "nova/session_tls.h"
#include "nova/identity.h"
#include "../components/nova/cert_internal.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wolfssl/ssl.h>
#include <wolfssl/wolfio.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/coding.h>
#include <wolfssl/wolfcrypt/sha.h>

#define CERT_CAP 8192u
#define PIPE_CAP (128u * 1024u)
#define TEST_NOW INT64_C(1700000000)

typedef union {
    max_align_t alignment;
    struct {
        size_t size;
        int client;
    } meta;
} allocation;

static size_t alloc_calls;
static size_t fail_at;
static size_t live;
static size_t client_live;
static size_t client_peak;
static int did_fail;
static int client_side;

static void *tracked_malloc(size_t size)
{
    allocation *p;
    if (client_side) {
        alloc_calls++;
        if (fail_at && alloc_calls == fail_at) {
            did_fail = 1;
            return NULL;
        }
    }
    p = malloc(sizeof(*p) + size);
    if (!p) {
        return NULL;
    }
    p->meta.size = size;
    p->meta.client = client_side;
    live++;
    if (p->meta.client) {
        client_live += size;
        if (client_live > client_peak) {
            client_peak = client_live;
        }
    }
    return p + 1;
}

static void tracked_free(void *ptr)
{
    if (ptr) {
        allocation *p = (allocation *)ptr - 1;
        assert(live);
        live--;
        if (p->meta.client) {
            assert(client_live >= p->meta.size);
            client_live -= p->meta.size;
        }
        free(p);
    }
}

static void *tracked_realloc(void *ptr, size_t size)
{
    allocation *p;
    size_t old;
    int client;
    if (!ptr) {
        return tracked_malloc(size);
    }
    if (!size) {
        tracked_free(ptr);
        return NULL;
    }
    if (client_side) {
        alloc_calls++;
        if (fail_at && alloc_calls == fail_at) {
            did_fail = 1;
            return NULL;
        }
    }
    p = (allocation *)ptr - 1;
    old = p->meta.size;
    client = p->meta.client;
    p = realloc(p, sizeof(*p) + size);
    if (!p) {
        return NULL;
    }
    p->meta.size = size;
    if (client) {
        client_live = client_live - old + size;
        if (client_live > client_peak) {
            client_peak = client_live;
        }
    }
    return p + 1;
}

static const uint8_t algorithm[] = {
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13
};
static const uint8_t root_name[] = {
    0x30, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03,
    0x0c, 0x04, 'r', 'o', 'o', 't'
};
static const uint8_t leaf_name[] = {
    0x30, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03,
    0x0c, 0x04, 'l', 'e', 'a', 'f'
};
static const uint8_t validity[] = {
    0x30, 0x1e, 0x17, 0x0d, '2', '0', '0', '1', '0', '1', '0', '0', '0', '0', '0', '0', 'Z',
    0x17, 0x0d, '4', '9', '1', '2', '3', '1', '2', '3', '5', '9', '5', '9', 'Z'
};
static const uint8_t future_validity[] = {
    0x30, 0x1e, 0x17, 0x0d, '4', '0', '0', '1', '0', '1', '0', '0', '0', '0', '0', '0', 'Z',
    0x17, 0x0d, '4', '1', '1', '2', '3', '1', '2', '3', '5', '9', '5', '9', 'Z'
};
static const uint8_t ca_ext[] = {
    0xa3, 0x13, 0x30, 0x11, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13,
    0x01, 0x01, 0xff, 0x04, 0x05, 0x30, 0x03, 0x01, 0x01, 0xff
};
static const uint8_t leaf_ext[] = {
    0xa3, 0x2d, 0x30, 0x2b,
    0x30, 0x13, 0x06, 0x03, 0x55, 0x1d, 0x25, 0x04, 0x0c, 0x30, 0x0a,
    0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01,
    0x30, 0x14, 0x06, 0x03, 0x55, 0x1d, 0x11, 0x04, 0x0d, 0x30, 0x0b,
    0x82, 0x09, 'l', 'o', 'c', 'a', 'l', 'h', 'o', 's', 't'
};

typedef struct {
    uint8_t key[NOVA_IDENTITY_KEY_DER_MAX];
    size_t key_len;
    uint8_t cert[CERT_CAP];
    size_t cert_len;
} material;

static void header(uint8_t *p, uint8_t tag, size_t len)
{
    p[0] = tag;
    p[1] = 0x82;
    p[2] = (uint8_t)(len >> 8);
    p[3] = (uint8_t)len;
}

static void append(uint8_t *buf, size_t *pos, const uint8_t *src, size_t len)
{
    assert(*pos + len <= CERT_CAP);
    memcpy(buf + *pos, src, len);
    *pos += len;
}

static void make_cert(material *out, const material *issuer, WC_RNG *rng, int ca, int eku,
    int future)
{
    static const uint8_t version[] = {0xa0, 3, 2, 1, 2};
    static const uint8_t serial[] = {2, 1, 1};
    wc_MlDsaKey *key = malloc(sizeof(*key));
    word32 index = 0;
    word32 sig_len = WC_MLDSA_87_SIG_SIZE;
    size_t pos = 8;
    size_t spki_len;
    size_t info_len;
    assert(key != NULL);
    assert(nova_identity_generate(rng, out->key, sizeof(out->key), &out->key_len) == 0);
    const material *signer = ca ? out : issuer;
    assert(signer != NULL);
    append(out->cert, &pos, version, sizeof(version));
    append(out->cert, &pos, serial, sizeof(serial));
    append(out->cert, &pos, algorithm, sizeof(algorithm));
    append(out->cert, &pos, root_name, sizeof(root_name));
    append(out->cert, &pos, future ? future_validity : validity, sizeof(validity));
    append(out->cert, &pos, ca ? root_name : leaf_name, sizeof(root_name));
    assert(nova_identity_spki(out->key, out->key_len, out->cert + pos,
        NOVA_IDENTITY_SPKI_DER_MAX, &spki_len) == 0);
    pos += spki_len;
    if (ca) {
        append(out->cert, &pos, ca_ext, sizeof(ca_ext));
    } else {
        size_t start = pos;
        append(out->cert, &pos, leaf_ext, sizeof(leaf_ext));
        out->cert[start + 24] = (uint8_t)eku;
    }
    info_len = pos - 4;
    header(out->cert + 4, 0x30, info_len - 4);
    append(out->cert, &pos, algorithm, sizeof(algorithm));
    header(out->cert + pos, 3, WC_MLDSA_87_SIG_SIZE + 1);
    pos += 4;
    out->cert[pos++] = 0;
    assert(pos + sig_len <= CERT_CAP);
    header(out->cert, 0x30, pos + sig_len - 4);
    assert(wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) == 0);
    assert(wc_MlDsaKey_SetParams(key, WC_ML_DSA_87) == 0);
    assert(wc_MlDsaKey_PrivateKeyDecode(key, signer->key, (word32)signer->key_len, &index) == 0);
    assert(wc_MlDsaKey_SignCtx(key, NULL, 0, out->cert + pos, &sig_len, out->cert + 4,
        (word32)info_len, rng) == 0);
    out->cert_len = pos + sig_len;
    wc_MlDsaKey_Free(key);
    memset(key, 0, sizeof(*key));
    free(key);
}

typedef struct {
    uint8_t data[PIPE_CAP];
    size_t read;
    size_t write;
} pipe_buffer;

typedef struct {
    pipe_buffer to_server;
    pipe_buffer to_client;
    WOLFSSL_CTX *ctx;
    WOLFSSL *server;
    const material *client;
    uint64_t ticks;
    int64_t now;
    int one_byte;
    int alternate_want;
    int calls;
    int silent;
    int silent_upgrade;
    int block_writes;
    int limit_writes;
    int tick_writes;
    uint32_t tick_next_read;
    size_t write_allow;
    int cancel;
    int close_early;
    int server_done;
    int server_failed;
    int client_seen;
    char request[512];
    size_t request_len;
    int upgrade_mode;
    char response[NOVA_WS_HEADERS_MAX + 256];
    size_t response_len;
    size_t response_sent;
} test_io;

static int pipe_read(pipe_buffer *p, uint8_t *buf, size_t cap, int one_byte)
{
    size_t len = p->write - p->read;
    if (!len) {
        return WOLFSSL_CBIO_ERR_WANT_READ;
    }
    if (len > cap) {
        len = cap;
    }
    if (one_byte && len > 1) {
        len = 1;
    }
    memcpy(buf, p->data + p->read, len);
    p->read += len;
    return (int)len;
}

static int pipe_write(pipe_buffer *p, const uint8_t *buf, size_t len, int one_byte)
{
    if (p->read == p->write) {
        p->read = 0;
        p->write = 0;
    }
    if (one_byte && len > 1) {
        len = 1;
    }
    if (len > PIPE_CAP - p->write) {
        return WOLFSSL_CBIO_ERR_WANT_WRITE;
    }
    memcpy(p->data + p->write, buf, len);
    p->write += len;
    return (int)len;
}

static int server_recv(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    test_io *io = ctx;
    (void)ssl;
    return pipe_read(&io->to_server, (uint8_t *)buf, (size_t)len, io->one_byte);
}

static int server_send(WOLFSSL *ssl, char *buf, int len, void *ctx)
{
    test_io *io = ctx;
    (void)ssl;
    return pipe_write(&io->to_client, (const uint8_t *)buf, (size_t)len, io->one_byte);
}

static int server_verify(int valid, WOLFSSL_X509_STORE_CTX *store)
{
    test_io *io = store->userCtx;
    if (!valid && store->error == ASN_NO_SIGNER_E && store->error_depth == 0 &&
        store->totalCerts > 0 && store->certs &&
        store->certs[0].length == io->client->cert_len &&
        !memcmp(store->certs[0].buffer, io->client->cert, io->client->cert_len)) {
        io->client_seen = 1;
        return 1;
    }
    return 0;
}

static void server_upgrade(test_io *io)
{
    static const char guid[] = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    char input[61];
    uint8_t digest[WC_SHA_DIGEST_SIZE];
    uint8_t encoded[32];
    word32 encoded_len = sizeof(encoded);
    int n;
    if (io->silent_upgrade || io->response_sent) {
        return;
    }
    if (!io->response_len) {
        n = wolfSSL_read(io->server, io->request + io->request_len,
            (int)(sizeof(io->request) - 1 - io->request_len));
        if (n <= 0) {
            return;
        }
        io->request_len += (size_t)n;
        io->request[io->request_len] = '\0';
        if (!strstr(io->request, "\r\n\r\n")) {
            return;
        }
        char *key = strstr(io->request, "Sec-WebSocket-Key: ");
        assert(key);
        key += strlen("Sec-WebSocket-Key: ");
        memcpy(input, key, 24);
        memcpy(input + 24, guid, sizeof(guid) - 1);
        assert(wc_ShaHash((const uint8_t *)input, 60, digest) == 0);
        assert(Base64_Encode_NoNl(digest, sizeof(digest), encoded, &encoded_len) == 0);
        encoded[encoded_len] = '\0';
        if (io->upgrade_mode == 1) {
            encoded[0] = encoded[0] == 'A' ? 'B' : 'A';
        }
        if (io->upgrade_mode == 2) {
            n = snprintf(io->response, sizeof(io->response),
                "HTTP/1.1 403 Forbidden\r\nx-nova-reason: refused\r\n\r\n");
        } else if (io->upgrade_mode == 5) {
            static const char prefix[] = "HTTP/1.1 403 Forbidden\r\nx-nova-reason: ";
            size_t pos = sizeof(prefix) - 1;
            memcpy(io->response, prefix, pos);
            memset(io->response + pos, 'r', 127);
            pos += 127;
            memcpy(io->response + pos, "\r\n\r\n", 4);
            n = (int)(pos + 4);
        } else if (io->upgrade_mode == 3) {
            memcpy(io->response, "HTTP/1.1 101 OK\r\nX: ", 20);
            memset(io->response + 20, 'a', NOVA_WS_HEADERS_MAX);
            n = (int)NOVA_WS_HEADERS_MAX + 20;
        } else {
            n = snprintf(io->response, sizeof(io->response),
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                "Connection: Upgrade\r\nSec-WebSocket-Accept: %s\r\n\r\n", encoded);
            if (io->upgrade_mode == 4) {
                io->response[n++] = (char)0x81;
                io->response[n++] = 1;
                io->response[n++] = 'z';
            }
        }
        assert(n > 0 && (size_t)n < sizeof(io->response));
        io->response_len = (size_t)n;
    }
    n = wolfSSL_write(io->server, io->response, (int)io->response_len);
    if (n > 0) {
        io->response_sent = (size_t)n;
    }
}

static void pump(test_io *io)
{
    int result;
    int error;
    int old = client_side;
    if (io->silent || io->server_failed) {
        return;
    }
    client_side = 0;
    if (io->server_done) {
        server_upgrade(io);
        client_side = old;
        return;
    }
    result = wolfSSL_accept(io->server);
    if (result == WOLFSSL_SUCCESS) {
        io->server_done = 1;
    } else {
        error = wolfSSL_get_error(io->server, result);
        if (error != WOLFSSL_ERROR_WANT_READ && error != WOLFSSL_ERROR_WANT_WRITE) {
            io->server_failed = 1;
        }
    }
    client_side = old;
}

static int recv_data(void *ctx, uint8_t *buf, size_t len)
{
    test_io *io = ctx;
    int n;
    if (io->close_early) {
        return 0;
    }
    if (io->alternate_want && (++io->calls & 1)) {
        return NOVA_SESSION_IO_WANT;
    }
    pump(io);
    n = pipe_read(&io->to_client, buf, len, io->one_byte);
    if (n > 0 && io->tick_next_read) {
        io->ticks += io->tick_next_read;
        io->tick_next_read = 0;
    }
    if (n == WOLFSSL_CBIO_ERR_WANT_READ) {
        return io->server_failed ? 0 : NOVA_SESSION_IO_WANT;
    }
    return n;
}

static int send_data(void *ctx, const uint8_t *buf, size_t len)
{
    test_io *io = ctx;
    if (io->block_writes || (io->limit_writes && !io->write_allow) ||
        (io->alternate_want && (++io->calls & 1))) {
        return NOVA_SESSION_IO_WANT;
    }
    if (io->limit_writes && len > io->write_allow) {
        len = io->write_allow;
    }
    int n = pipe_write(&io->to_server, buf, len, io->one_byte);
    if (n > 0 && io->limit_writes) {
        io->write_allow -= (size_t)n;
    }
    if (n > 0 && io->tick_writes) {
        io->ticks++;
    }
    return n == WOLFSSL_CBIO_ERR_WANT_WRITE ? NOVA_SESSION_IO_WANT : n;
}

static int64_t now(void *ctx)
{
    return ((test_io *)ctx)->now;
}

static uint64_t ticks(void *ctx)
{
    return ((test_io *)ctx)->ticks;
}

static int wait_ready(void *ctx, int writing, uint32_t max_ms)
{
    test_io *io = ctx;
    (void)writing;
    if (io->cancel) {
        return -1;
    }
    if (io->silent || io->block_writes || (io->limit_writes && !io->write_allow) ||
        (io->silent_upgrade && io->server_done)) {
        io->ticks += max_ms;
    } else {
        pump(io);
    }
    return 0;
}

static int setup_server(test_io *io, const material *ca, const material *server,
    const material *signing_key, const material *client, int group)
{
    (void)ca;
    memset(io, 0, sizeof(*io));
    io->now = TEST_NOW;
    io->client = client;
    io->ctx = wolfSSL_CTX_new(wolfTLSv1_3_server_method());
    if (!io->ctx) {
        return -1;
    }
    wolfSSL_CTX_SetIORecv(io->ctx, server_recv);
    wolfSSL_CTX_SetIOSend(io->ctx, server_send);
    wolfSSL_CTX_set_verify(io->ctx, WOLFSSL_VERIFY_PEER | WOLFSSL_VERIFY_FAIL_IF_NO_PEER_CERT,
        server_verify);
    if (wolfSSL_CTX_set_cipher_list(io->ctx, "TLS13-AES256-GCM-SHA384") != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_set_groups(io->ctx, &group, 1) != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_use_certificate_buffer(io->ctx, server->cert, (long)server->cert_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS ||
        wolfSSL_CTX_use_PrivateKey_buffer(io->ctx, signing_key->key, (long)signing_key->key_len,
            WOLFSSL_FILETYPE_ASN1) != WOLFSSL_SUCCESS) {
        return -1;
    }
    io->server = wolfSSL_new(io->ctx);
    if (!io->server) {
        return -1;
    }
    wolfSSL_SetIOReadCtx(io->server, io);
    wolfSSL_SetIOWriteCtx(io->server, io);
    wolfSSL_SetCertCbCtx(io->server, io);
    return 0;
}

static void free_server(test_io *io)
{
    if (io->server) {
        wolfSSL_free(io->server);
    }
    if (io->ctx) {
        wolfSSL_CTX_free(io->ctx);
    }
}

static nova_session *open_session(test_io *io, const material *ca, const material *client,
    const char *host, uint32_t step, uint32_t total, int *error)
{
    nova_session_config cfg = {host, ca->cert, ca->cert_len, client->cert, client->cert_len,
        client->key, client->key_len, step, total, 1024, NULL, NULL, 0};
    nova_session_io ops = {recv_data, send_data, now, ticks, wait_ready, io};
    return nova_session_open(&cfg, &ops, error);
}

enum {
    CASE_ONE_BYTE = 1,
    CASE_WANT = 2,
    CASE_SILENT = 4,
    CASE_CANCEL = 8,
    CASE_CLOSE = 16,
    CASE_SILENT_UPGRADE = 32
};

static void exercise(test_io *io, const material *root, const material *pinned,
    const material *server, const material *signing_key, const material *client,
    const char *host, int64_t at, int group, int flags, uint32_t step, uint32_t total,
    int expected)
{
    int error = 0;
    size_t baseline = live;
    assert(setup_server(io, root, server, signing_key, client, group) == 0);
    io->one_byte = !!(flags & CASE_ONE_BYTE);
    io->alternate_want = !!(flags & CASE_WANT);
    io->silent = !!(flags & CASE_SILENT);
    io->silent_upgrade = !!(flags & CASE_SILENT_UPGRADE);
    io->cancel = !!(flags & CASE_CANCEL);
    io->close_early = !!(flags & CASE_CLOSE);
    io->now = at;
    client_side = 1;
    nova_session *session = open_session(io, pinned, client, host, step, total, &error);
    client_side = 0;
    if (expected == 0) {
        assert(session != NULL && error == 0);
        for (int i = 0; i < 100000 && !io->server_done && !io->server_failed; i++) {
            pump(io);
        }
        assert(io->server_done && io->client_seen);
    } else {
        if (session != NULL || error != expected) {
            fprintf(stderr, "case flags=%d group=%d expected=%d got=%d session=%p\n",
                flags, group, expected, error, (void *)session);
        }
        assert(session == NULL && error == expected);
    }
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_anchors(test_io *io, const material *a, const material *b,
    const material *server_a, const material *server_b, const material *server_c,
    const material *client)
{
    const material *servers[] = {server_a, server_b, server_c};
    nova_session_anchor anchors[] = {{a->cert, a->cert_len}, {b->cert, b->cert_len}};
    for (size_t i = 0; i < 3; i++) {
        size_t baseline = live;
        int error = 0;
        nova_session_config cfg = {"localhost", a->cert, a->cert_len, client->cert,
            client->cert_len, client->key, client->key_len, 10000, 30000, 1024, NULL,
            anchors, 2};
        nova_session_io ops = {recv_data, send_data, now, ticks, wait_ready, io};
        assert(setup_server(io, a, servers[i], servers[i], client, WOLFSSL_ML_KEM_1024) == 0);
        client_side = 1;
        nova_session *session = nova_session_open(&cfg, &ops, &error);
        client_side = 0;
        if (i < 2) {
            assert(session != NULL && error == 0);
        } else {
            assert(session == NULL && error == NOVA_SESSION_IDENTITY);
        }
        nova_session_free(session);
        free_server(io);
        assert(live == baseline && client_live == 0);
    }
}

static void test_send(test_io *io, const material *root, const material *server,
    const material *client)
{
    int error = 0;
    size_t baseline = live;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 10000, 30000, &error);
    assert(session && error == 0);
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"hello", 5) == 0);
    client_side = 0;
    uint8_t frame[32];
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 11 && frame[0] == 0x81 && frame[1] == 0x85);
    for (size_t i = 0; i < 5; i++) {
        assert((frame[6 + i] ^ frame[2 + i % 4]) == (uint8_t)"hello"[i]);
    }
    static const uint8_t binary[] = {0, 0xff};
    assert(nova_session_send(session, NOVA_WS_BINARY, binary, sizeof(binary)) == 0);
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 8 && frame[0] == 0x82 && frame[1] == 0x82);
    assert((frame[6] ^ frame[2]) == 0 && (frame[7] ^ frame[3]) == 0xff);
    assert(nova_session_send(session, NOVA_WS_TEXT, NULL, 0) == 0);
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 6 && frame[0] == 0x81 && frame[1] == 0x80);
    static const uint8_t messages[] = {0x82, 2, 0, 0xff, 0x81, 0};
    assert(wolfSSL_write(io->server, messages, sizeof(messages)) == sizeof(messages));
    nova_ws_message message;
    assert(nova_session_poll(session, 100, &message) == 1);
    assert(message.type == NOVA_WS_BINARY && message.len == 2 && !message.skipped);
    assert(message.data[0] == 0 && message.data[1] == 0xff);
    assert(nova_session_poll(session, 100, &message) == 1);
    assert(message.type == NOVA_WS_TEXT && message.len == 0 && !message.skipped);
    static const uint8_t incoming[] = {0x81, 5, 'w', 'o', 'r', 'l', 'd'};
    assert(wolfSSL_write(io->server, incoming, sizeof(incoming)) == sizeof(incoming));
    assert(nova_session_poll(session, 100, &message) == 1);
    assert(message.type == NOVA_WS_TEXT && message.len == 5 && !message.skipped);
    assert(!memcmp(message.data, "world", 5));
    static const uint8_t ping[] = {0x89, 1, 'p', 0x81, 1, 'x'};
    uint64_t activity = nova_session_activity(session);
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    assert(nova_session_poll(session, 100, &message) == 1);
    assert(message.type == NOVA_WS_TEXT && message.len == 1 && message.data[0] == 'x');
    assert(nova_session_activity(session) == activity + 2);
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && frame[1] == 0x81);
    assert((frame[6] ^ frame[2]) == 'p');
    static const uint8_t close_frame[] = {0x88, 2, 0x03, 0xe8};
    assert(wolfSSL_write(io->server, close_frame, sizeof(close_frame)) == sizeof(close_frame));
    assert(nova_session_poll(session, 100, &message) == NOVA_SESSION_CLOSED);
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 8 && frame[0] == 0x88 && frame[1] == 0x82);
    assert((frame[6] ^ frame[2]) == 0x03 && (frame[7] ^ frame[3]) == 0xe8);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_upgrades(test_io *io, const material *root, const material *server,
    const material *client)
{
    for (int mode = 1; mode <= 5; mode++) {
        int error = 0;
        size_t baseline = live;
        nova_session_http_error http;
        nova_session_config cfg = {"localhost", root->cert, root->cert_len, client->cert,
            client->cert_len, client->key, client->key_len, 100, 1000, 1024, &http, NULL, 0};
        nova_session_io ops = {recv_data, send_data, now, ticks, wait_ready, io};
        assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
        io->upgrade_mode = mode;
        client_side = 1;
        nova_session *session = nova_session_open(&cfg, &ops, &error);
        client_side = 0;
        if (mode == 4) {
            nova_ws_message message;
            assert(session && error == 0);
            assert(nova_session_poll(session, 0, &message) == 1);
            assert(message.type == NOVA_WS_TEXT && message.len == 1 && message.data[0] == 'z');
        } else {
            assert(!session);
            assert(error == (mode == 2 || mode == 5 ? NOVA_SESSION_HTTP :
                NOVA_SESSION_PROTOCOL));
            if (mode == 2) {
                assert(http.status == 403 && !strcmp(http.reason, "refused"));
            } else if (mode == 5) {
                assert(http.status == 403 && strlen(http.reason) == 127);
                for (size_t i = 0; i < 127; i++) {
                    assert(http.reason[i] == 'r');
                }
                assert(http.reason[127] == '\0');
            }
        }
        nova_session_free(session);
        free_server(io);
        assert(live == baseline && client_live == 0);
    }
}

static void test_transport_end(test_io *io, const material *root, const material *server,
    const material *client)
{
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    io->close_early = 1;
    int result = nova_session_poll(session, 100, &message);
    assert(result == NOVA_SESSION_CLOSED || result == NOVA_SESSION_TRANSPORT);
    assert(nova_session_poll(session, 0, &message) == result);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_bad_record(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t frame[] = {0x81, 1, 'x'};
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, frame, sizeof(frame)) == sizeof(frame));
    assert(io->to_client.write > io->to_client.read);
    io->to_client.data[io->to_client.write - 1] ^= 1;
    assert(nova_session_poll(session, 100, &message) == NOVA_SESSION_TLS);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_TLS);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_ping_flood(test_io *io, const material *root, const material *server,
    const material *client)
{
    uint8_t flood[300];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    for (size_t i = 0; i < sizeof(flood); i += 3) {
        flood[i] = 0x89;
        flood[i + 1] = 1;
        flood[i + 2] = 'p';
    }
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, flood, sizeof(flood)) == sizeof(flood));
    io->tick_writes = 1;
    uint64_t before = io->ticks;
    assert(nova_session_poll(session, 5, &message) == 0);
    assert(io->ticks - before == 5);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_large_message(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t head[] = {0x82, 0x7f, 0, 0, 0, 0, 0, 0x10, 0, 0};
    static const uint8_t small[] = {0x82, 1, 0x42};
    uint8_t chunk[8192] = {0};
    size_t left = NOVA_WS_MESSAGE_MAX;
    size_t baseline = live;
    int error = 0;
    int result = 0;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, head, sizeof(head)) == sizeof(head));
    assert(nova_session_poll(session, 0, &message) == 0);
    while (left) {
        size_t count = left < sizeof(chunk) ? left : sizeof(chunk);
        assert(wolfSSL_write(io->server, chunk, (int)count) == (int)count);
        left -= count;
        do {
            result = nova_session_poll(session, 0, &message);
            assert(result >= 0);
        } while (!result && io->to_client.read < io->to_client.write);
    }
    for (int i = 0; i < 100 && !result; i++) {
        result = nova_session_poll(session, 0, &message);
        assert(result >= 0);
    }
    assert(result == 1 && message.type == NOVA_WS_BINARY && message.skipped);
    assert(message.len == NOVA_WS_MESSAGE_MAX && !message.data);
    assert(wolfSSL_write(io->server, small, sizeof(small)) == sizeof(small));
    assert(nova_session_poll(session, 0, &message) == 1);
    assert(message.type == NOVA_WS_BINARY && message.len == 1 && message.data[0] == 0x42);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_fragmented(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t first[] = {0x01, 2, 'a', 'b'};
    static const uint8_t last[] = {0x80, 2, 'c', 'd'};
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, first, sizeof(first)) == sizeof(first));
    io->one_byte = 1;
    io->alternate_want = 1;
    for (int i = 0; i < 10000 && io->to_client.read < io->to_client.write; i++) {
        assert(nova_session_poll(session, 0, &message) == 0);
    }
    assert(io->to_client.read == io->to_client.write);
    assert(nova_session_poll(session, 0, &message) == 0);
    io->one_byte = 0;
    assert(wolfSSL_write(io->server, last, sizeof(last)) == sizeof(last));
    io->one_byte = 1;
    int result = 0;
    for (int i = 0; i < 10000 && !result; i++) {
        result = nova_session_poll(session, 0, &message);
    }
    assert(result == 1 && message.type == NOVA_WS_TEXT && message.len == 4);
    assert(!memcmp(message.data, "abcd", 4));
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_step_send(test_io *io, const material *root, const material *server,
    const material *client)
{
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(nova_session_send_start(session, NOVA_WS_TEXT, (const uint8_t *)"hello", 5) == 0);
    io->block_writes = 1;
    uint64_t before = io->ticks;
    assert(nova_session_send_step(session, 0) == 0);
    assert(io->ticks == before);
    io->block_writes = 0;
    assert(nova_session_send_step(session, 0) == 1);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 11 && frame[0] == 0x81 && frame[1] == 0x85);
    for (size_t i = 0; i < 5; i++) {
        assert((frame[6 + i] ^ frame[2 + i % 4]) == (uint8_t)"hello"[i]);
    }
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_step_send_timeout(test_io *io, const material *root, const material *server,
    const material *client)
{
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 10, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(nova_session_send_start(session, NOVA_WS_TEXT, (const uint8_t *)"hello", 5) == 0);
    io->limit_writes = 1;
    io->write_allow = 10;
    uint64_t before = io->ticks;
    assert(nova_session_send_step(session, 3) == 0);
    assert(io->ticks - before == 3 && io->write_allow == 0);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_PROTOCOL);
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) ==
        NOVA_SESSION_PROTOCOL);
    assert(nova_session_send_step(session, 3) == 0);
    assert(nova_session_send_step(session, 4) == NOVA_SESSION_TIMEOUT);
    io->limit_writes = 0;
    assert(nova_session_send_step(session, 0) == NOVA_SESSION_TIMEOUT);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_TIMEOUT);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_partial_send(test_io *io, const material *root, const material *server,
    const material *client)
{
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 10, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    io->limit_writes = 1;
    io->write_allow = 10;
    if (io->to_server.read == io->to_server.write) {
        io->to_server.read = 0;
        io->to_server.write = 0;
    }
    size_t before = io->to_server.write;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"hello", 5) ==
        NOVA_SESSION_TIMEOUT);
    assert(io->to_server.write == before + 10);
    io->limit_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) ==
        NOVA_SESSION_TIMEOUT);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_TIMEOUT);
    assert(nova_session_close(session) == NOVA_SESSION_TIMEOUT);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_blocked_close(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t close_frame[] = {0x88, 2, 0x03, 0xe8};
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, close_frame, sizeof(close_frame)) == sizeof(close_frame));
    io->block_writes = 1;
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_CLOSED);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_CLOSED);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_partial_pong(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t ping[] = {0x89, 1, 'p'};
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    io->limit_writes = 1;
    io->write_allow = 10;
    assert(nova_session_poll(session, 0, &message) == 0);
    assert(io->write_allow == 0);
    io->limit_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) == 0);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && (frame[6] ^ frame[2]) == 'p');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x81 && (frame[6] ^ frame[2]) == 'x');
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_late_ping(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t ping[] = {0x89, 1, 'p'};
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    io->block_writes = 1;
    io->tick_next_read = 4;
    uint64_t before = io->ticks;
    assert(nova_session_poll(session, 5, &message) == 0);
    assert(io->ticks - before == 5);
    io->block_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) == 0);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && (frame[6] ^ frame[2]) == 'p');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x81 && (frame[6] ^ frame[2]) == 'x');
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_separate_pings(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t first[] = {0x89, 1, 'a'};
    static const uint8_t next[] = {0x89, 1, 'b', 0x89, 1, 'c'};
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, first, sizeof(first)) == sizeof(first));
    io->block_writes = 1;
    assert(nova_session_poll(session, 0, &message) == 0);
    assert(wolfSSL_write(io->server, next, sizeof(next)) == sizeof(next));
    assert(nova_session_poll(session, 0, &message) == 0);
    io->block_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) == 0);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && (frame[6] ^ frame[2]) == 'a');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && (frame[6] ^ frame[2]) == 'c');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x81 && (frame[6] ^ frame[2]) == 'x');
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_close_pending(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t ping[] = {0x89, 1, 'p'};
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    io->block_writes = 1;
    assert(nova_session_poll(session, 0, &message) == 0);
    io->block_writes = 0;
    assert(nova_session_close(session) == 0);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && (frame[6] ^ frame[2]) == 'p');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 6 && frame[0] == 0x88);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_pending_timeout(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t ping[] = {0x89, 1, 'p'};
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 10, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    io->block_writes = 1;
    assert(nova_session_poll(session, 0, &message) == 0);
    io->ticks += 10;
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_TIMEOUT);
    io->block_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) ==
        NOVA_SESSION_TIMEOUT);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_pending_pong(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t ping[] = {0x89, 1, 'p', 0x89, 1, 'q', 0x89, 1, 'r'};
    uint8_t frame[32];
    int error = 0;
    size_t baseline = live;
    nova_ws_message message;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 100, 1000, &error);
    assert(session && error == 0);
    client_side = 0;
    assert(wolfSSL_write(io->server, ping, sizeof(ping)) == sizeof(ping));
    io->block_writes = 1;
    uint64_t before = io->ticks;
    assert(nova_session_poll(session, 0, &message) == 0);
    assert(io->ticks == before);
    io->block_writes = 0;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) == 0);
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && frame[1] == 0x81);
    assert((frame[6] ^ frame[2]) == 'p');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x8a && frame[1] == 0x81);
    assert((frame[6] ^ frame[2]) == 'r');
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 7 && frame[0] == 0x81 && frame[1] == 0x81);
    assert((frame[6] ^ frame[2]) == 'x');
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void test_close(test_io *io, const material *root, const material *server,
    const material *client)
{
    int error = 0;
    uint8_t frame[32];
    size_t baseline = live;
    assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
    client_side = 1;
    nova_session *session = open_session(io, root, client, "localhost", 10000, 30000, &error);
    assert(session && error == 0);
    assert(nova_session_close(session) == 0);
    client_side = 0;
    int n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n == 6 && frame[0] == 0x88 && frame[1] == 0x80);
    n = wolfSSL_read(io->server, frame, sizeof(frame));
    assert(n <= 0 && wolfSSL_get_error(io->server, n) == WOLFSSL_ERROR_ZERO_RETURN);
    nova_ws_message message;
    assert(nova_session_send(session, NOVA_WS_TEXT, (const uint8_t *)"x", 1) ==
        NOVA_SESSION_CLOSED);
    assert(nova_session_poll(session, 0, &message) == NOVA_SESSION_CLOSED);
    assert(nova_session_close(session) == NOVA_SESSION_CLOSED);
    nova_session_free(session);
    free_server(io);
    assert(live == baseline && client_live == 0);
}

static void message_allocation_tests(test_io *io, const material *root, const material *server,
    const material *client)
{
    static const uint8_t frame[] = {0x81, 5, 'h', 'e', 'l', 'l', 'o'};
    for (int receive = 0; receive <= 1; receive++) {
        for (size_t nth = 1; ; nth++) {
            int error = 0;
            int result;
            size_t baseline = live;
            nova_ws_message message;
            assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
            client_side = 1;
            nova_session *session = open_session(io, root, client, "localhost", 100, 1000,
                &error);
            assert(session && error == 0);
            client_side = 0;
            if (receive) {
                assert(wolfSSL_write(io->server, frame, sizeof(frame)) == sizeof(frame));
            }
            alloc_calls = 0;
            did_fail = 0;
            fail_at = nth;
            client_side = 1;
            if (receive) {
                result = nova_session_poll(session, 100, &message);
            } else {
                result = nova_session_send(session, NOVA_WS_TEXT, frame + 2, 5);
            }
            client_side = 0;
            fail_at = 0;
            if (did_fail) {
                assert(result < 0);
            } else if (receive) {
                assert(result == 1 && message.type == NOVA_WS_TEXT && message.len == 5);
                assert(!memcmp(message.data, "hello", 5));
            } else {
                assert(result == 0);
            }
            nova_session_free(session);
            free_server(io);
            assert(live == baseline && client_live == 0);
            if (!did_fail) {
                printf("session %s allocation positions: %zu\n", receive ? "receive" : "send",
                    nth - 1);
                break;
            }
        }
    }
}

static void allocation_tests(test_io *io, const material *root, const material *server,
    const material *client)
{
    for (size_t nth = 1; ; nth++) {
        int error = 0;
        size_t baseline = live;
        assert(setup_server(io, root, server, server, client, WOLFSSL_ML_KEM_1024) == 0);
        alloc_calls = 0;
        did_fail = 0;
        fail_at = nth;
        client_side = 1;
        nova_session *session = open_session(io, root, client, "localhost", 10000, 30000,
            &error);
        client_side = 0;
        fail_at = 0;
        if (did_fail) {
            if (session) {
                fprintf(stderr, "allocation %zu succeeded unexpectedly\n", nth);
            }
            assert(session == NULL);
        } else {
            assert(session != NULL && error == 0);
            for (int i = 0; i < 100000 && !io->server_done && !io->server_failed; i++) {
                pump(io);
            }
            assert(io->server_done && io->client_seen);
        }
        nova_session_free(session);
        free_server(io);
        assert(live == baseline && client_live == 0);
        if (!did_fail) {
            printf("session TLS allocation positions: %zu\n", nth - 1);
            break;
        }
    }
}

int main(void)
{
    WC_RNG rng;
    material *root = calloc(1, sizeof(*root));
    material *other = calloc(1, sizeof(*other));
    material *server = calloc(1, sizeof(*server));
    material *client = calloc(1, sizeof(*client));
    material *wrong_eku = calloc(1, sizeof(*wrong_eku));
    material *future = calloc(1, sizeof(*future));
    material *third = calloc(1, sizeof(*third));
    material *server_b = calloc(1, sizeof(*server_b));
    material *server_c = calloc(1, sizeof(*server_c));
    test_io *io = malloc(sizeof(*io));
    int error = 0;
    assert(root && other && server && client && wrong_eku && future && third && server_b &&
        server_c && io);
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    assert(wc_InitRng(&rng) == 0);
    make_cert(root, NULL, &rng, 1, 0, 0);
    make_cert(other, NULL, &rng, 1, 0, 0);
    make_cert(third, NULL, &rng, 1, 0, 0);
    make_cert(server_b, other, &rng, 0, 1, 0);
    make_cert(server_c, third, &rng, 0, 1, 0);
    make_cert(server, root, &rng, 0, 1, 0);
    make_cert(client, root, &rng, 0, 2, 0);
    make_cert(wrong_eku, root, &rng, 0, 2, 0);
    make_cert(future, root, &rng, 0, 1, 1);
    assert(nova_check_server_certificate(server->cert, server->cert_len, root->cert,
        root->cert_len, "localhost", TEST_NOW) == 0);
    assert(nova_session_open(NULL, NULL, &error) == NULL && error == NOVA_SESSION_TRANSPORT);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_SILENT_UPGRADE, 10, 100, NOVA_SESSION_TIMEOUT);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, 0);
    size_t peak = client_peak;
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_ONE_BYTE, 10000, 30000, 0);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_WANT, 10000, 30000, 0);
    exercise(io, root, root, future, future, client, "localhost", INT64_C(2208988800),
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, 0);
    exercise(io, root, other, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_IDENTITY);
    exercise(io, root, root, server, server, client, "wrong.example", TEST_NOW,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_IDENTITY);
    exercise(io, root, root, server, server, client, "localhost", INT64_C(2524608000),
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_EXPIRED);
    exercise(io, root, root, server, server, client, "localhost", 0,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_NOT_YET_VALID);
    exercise(io, root, root, wrong_eku, wrong_eku, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_IDENTITY);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_512, 0, 10000, 30000, NOVA_SESSION_TLS);
    exercise(io, root, root, server, other, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, 0, 10000, 30000, NOVA_SESSION_TLS);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_SILENT, 10, 100, NOVA_SESSION_TIMEOUT);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_SILENT, 100, 10, NOVA_SESSION_TIMEOUT);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_SILENT | CASE_CANCEL, 10, 100, NOVA_SESSION_CANCELLED);
    exercise(io, root, root, server, server, client, "localhost", TEST_NOW,
        WOLFSSL_ML_KEM_1024, CASE_CLOSE, 10000, 30000, NOVA_SESSION_TRANSPORT);
    test_anchors(io, root, other, server, server_b, server_c, client);
    test_upgrades(io, root, server, client);
    test_transport_end(io, root, server, client);
    test_bad_record(io, root, server, client);
    test_blocked_close(io, root, server, client);
    test_step_send(io, root, server, client);
    test_step_send_timeout(io, root, server, client);
    test_partial_send(io, root, server, client);
    test_fragmented(io, root, server, client);
    test_ping_flood(io, root, server, client);
    test_large_message(io, root, server, client);
    test_send(io, root, server, client);
    test_close(io, root, server, client);
    test_pending_pong(io, root, server, client);
    test_partial_pong(io, root, server, client);
    test_late_ping(io, root, server, client);
    test_separate_pings(io, root, server, client);
    test_close_pending(io, root, server, client);
    test_pending_timeout(io, root, server, client);
    message_allocation_tests(io, root, server, client);
    allocation_tests(io, root, server, client);
    printf("session TLS peak client heap: %zu bytes\n", peak);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    assert(live == 0 && client_live == 0);
    memset(root, 0, sizeof(*root));
    memset(other, 0, sizeof(*other));
    memset(server, 0, sizeof(*server));
    memset(client, 0, sizeof(*client));
    memset(wrong_eku, 0, sizeof(*wrong_eku));
    memset(future, 0, sizeof(*future));
    free(root);
    free(other);
    free(server);
    free(client);
    free(wrong_eku);
    free(future);
    free(third);
    free(server_b);
    free(server_c);
    free(io);
    puts("session TLS tests passed");
    return 0;
}
