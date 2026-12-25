#include "nova/ws.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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
        assert(live);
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

static void refusal_tests(void)
{
    const uint8_t nonce[16] = "the sample nonce";
    static const char *const responses[] = {
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Accept: wrong\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\nBad name: x\r\n\r\n"
    };
    for (size_t i = 0; i < sizeof(responses) / sizeof(responses[0]); i++) {
        nova_ws_upgrade *u = nova_ws_upgrade_new("example.com", nonce);
        size_t used;
        assert(u != NULL);
        assert(nova_ws_upgrade_feed(u, (const uint8_t *)responses[i], strlen(responses[i]),
            &used) < 0);
        nova_ws_upgrade_free(u);
    }
    nova_ws_upgrade *u = nova_ws_upgrade_new("example.com", nonce);
    const char denied[] = "HTTP/1.1 403 Forbidden\r\nSec-WebSocket-Accept: irrelevant\r\n"
        "x-nova-reason: not-enrolled\r\n\r\ntail";
    size_t used;
    assert(nova_ws_upgrade_feed(u, (const uint8_t *)denied, sizeof(denied) - 1, &used) == 1);
    assert(used == sizeof(denied) - 1 - 4);
    assert(nova_ws_upgrade_status(u) == 403);
    assert(strcmp(nova_ws_upgrade_reason(u), "not-enrolled") == 0);
    nova_ws_upgrade_free(u);
}

static void frame_tests(void)
{
    const uint8_t input[] = {0x01, 0x02, 'h', 'e', 0x89, 0x01, '!',
        0x80, 0x03, 'l', 'l', 'o'};
    nova_ws_reader *r = nova_ws_reader_new(64);
    nova_ws_message message;
    size_t events = 0;
    assert(r != NULL);
    for (size_t i = 0; i < sizeof(input); i++) {
        size_t used;
        int ret = nova_ws_reader_feed(r, input + i, 1, &used, &message);
        assert(used == 1 && ret >= 0);
        if (ret == 1) {
            if (events++ == 0) {
                assert(message.type == NOVA_WS_PING && message.len == 1 && message.data[0] == '!');
            } else {
                assert(message.type == NOVA_WS_TEXT && message.len == 5 && !message.skipped);
                assert(memcmp(message.data, "hello", 5) == 0);
            }
        }
    }
    assert(events == 2);
    nova_ws_reader_free(r);
    r = nova_ws_reader_new(2);
    assert(r != NULL);
    const uint8_t large[] = {0x82, 0x03, 1, 2, 3};
    size_t used;
    assert(nova_ws_reader_feed(r, large, sizeof(large), &used, &message) == 1);
    assert(used == sizeof(large) && message.skipped && message.len == 3);
    nova_ws_reader_free(r);
    r = nova_ws_reader_new(8);
    const uint8_t masked[] = {0x81, 0x80};
    assert(nova_ws_reader_feed(r, masked, sizeof(masked), &used, &message) < 0);
    nova_ws_reader_free(r);
    static const uint8_t invalid[][5] = {
        {0xc1, 0x00}, {0x83, 0x00}, {0x80, 0x00}, {0x09, 0x00},
        {0x81, 0x7e, 0x00, 0x01, 'x'}, {0x81, 0x02, 0xc0, 0x80},
        {0x88, 0x01, 0x00}, {0x88, 0x02, 0x03, 0xed}
    };
    static const size_t lens[] = {2, 2, 2, 2, 5, 4, 3, 4};
    for (size_t i = 0; i < sizeof(lens) / sizeof(lens[0]); i++) {
        r = nova_ws_reader_new(8);
        assert(r != NULL);
        assert(nova_ws_reader_feed(r, invalid[i], lens[i], &used, &message) < 0);
        nova_ws_reader_free(r);
    }
    const uint8_t too_large[] = {0x82, 127, 0, 0, 0, 0, 0, 0x10, 0, 1};
    const uint8_t high_bit[] = {0x82, 127, 0x80, 0, 0, 0, 0, 0, 0, 0};
    const uint8_t long_ping[] = {0x89, 126, 0, 126};
    const uint8_t *bad[] = {too_large, high_bit, long_ping};
    const size_t bad_len[] = {sizeof(too_large), sizeof(high_bit), sizeof(long_ping)};
    for (size_t i = 0; i < 3; i++) {
        r = nova_ws_reader_new(16);
        assert(r != NULL);
        assert(nova_ws_reader_feed(r, bad[i], bad_len[i], &used, &message) < 0);
        nova_ws_reader_free(r);
    }
    WC_RNG rng;
    uint8_t frame[32];
    size_t written;
    assert(wc_InitRng(&rng) == 0);
    assert(nova_ws_frame_write(&rng, NOVA_WS_TEXT, (const uint8_t *)"hi", 2,
        frame, sizeof(frame), &written) == 0);
    assert(written == 8 && frame[0] == 0x81 && frame[1] == 0x82);
    assert((frame[6] ^ frame[2]) == 'h' && (frame[7] ^ frame[3]) == 'i');
    wc_FreeRng(&rng);
}

static void length_tests(void)
{
    static const size_t lengths[] = {0, 125, 126, 65535, 65536, 1024 * 1024};
    WC_RNG rng;
    uint8_t *payload = malloc(NOVA_WS_MESSAGE_MAX);
    uint8_t *frame = malloc(NOVA_WS_MESSAGE_MAX + 14);
    assert(payload && frame && wc_InitRng(&rng) == 0);
    memset(payload, 0x5a, NOVA_WS_MESSAGE_MAX);
    for (size_t j = 0; j < sizeof(lengths) / sizeof(lengths[0]); j++) {
        size_t n = lengths[j];
        size_t written;
        size_t h = n < 126 ? 2 : n <= 65535 ? 4 : 10;
        assert(nova_ws_frame_write(&rng, NOVA_WS_BINARY, payload, n, frame,
            NOVA_WS_MESSAGE_MAX + 14, &written) == 0);
        assert(written == n + h + 4 && (frame[1] & 0x80));
        for (size_t i = 0; i < n; i++) {
            assert((frame[h + 4 + i] ^ frame[h + i % 4]) == payload[i]);
        }
        frame[1] &= 0x7f;
        memmove(frame + h, payload, n);
        nova_ws_reader *r = nova_ws_reader_new(32);
        nova_ws_message message;
        size_t used;
        assert(r != NULL);
        assert(nova_ws_reader_feed(r, frame, h + n, &used, &message) == 1);
        assert(used == h + n && message.type == NOVA_WS_BINARY && message.len == n);
        assert(message.skipped == (n > 32));
        if (n && !message.skipped) {
            assert(memcmp(message.data, payload, n) == 0);
        }
        nova_ws_reader_free(r);
    }
    wc_FreeRng(&rng);
    free(frame);
    free(payload);
}

static void allocation_tests(void)
{
    const uint8_t nonce[16] = "the sample nonce";
    const uint8_t frame[] = {0x82, 0x03, 1, 2, 3};
    WC_RNG rng;
    assert(wc_InitRng(&rng) == 0);
    size_t baseline = live;
    for (size_t nth = 1; ; nth++) {
        nova_ws_upgrade *u;
        nova_ws_reader *r;
        nova_ws_message message;
        size_t used;
        allocs = 0;
        did_fail = 0;
        fail_at = nth;
        u = nova_ws_upgrade_new("example.com", nonce);
        if (u) {
            nova_ws_upgrade_free(u);
        }
        r = nova_ws_reader_new(16);
        if (r) {
            int ret = nova_ws_reader_feed(r, frame, sizeof(frame), &used, &message);
            if (ret == 1) {
                assert(message.len == 3 && memcmp(message.data, frame + 2, 3) == 0);
            } else {
                assert(ret < 0 && did_fail);
            }
            nova_ws_reader_free(r);
        }
        uint8_t output[32];
        size_t written = 1;
        int write_ret = nova_ws_frame_write(&rng, NOVA_WS_BINARY, frame + 2, 3,
            output, sizeof(output), &written);
        if (write_ret) {
            assert(did_fail && written == 0);
        } else {
            assert(written == 9);
        }
        fail_at = 0;
        assert(live == baseline);
        if (!did_fail) {
            break;
        }
    }
    wc_FreeRng(&rng);
}

static void mutation_tests(void)
{
    const uint8_t base[] = {0x81, 0x05, 'h', 'e', 'l', 'l', 'o'};
    unsigned random = 0x12345678;
    for (size_t i = 0; i < 20000; i++) {
        uint8_t frame[sizeof(base)];
        nova_ws_message message;
        size_t used;
        memcpy(frame, base, sizeof(frame));
        random = random * 1664525u + 1013904223u;
        frame[random % sizeof(frame)] ^= (uint8_t)(1u << (random % 8));
        nova_ws_reader *r = nova_ws_reader_new(64);
        assert(r != NULL);
        (void)nova_ws_reader_feed(r, frame, sizeof(frame), &used, &message);
        nova_ws_reader_free(r);
    }
}

int main(void)
{
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    const uint8_t nonce[16] = "the sample nonce";
    const char request[] = "GET / HTTP/1.1\r\nHost: example.com\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        "Sec-WebSocket-Version: 13\r\n\r\n";
    const char response[] = "HTTP/1.1 101 Switching Protocols\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\nX";
    nova_ws_upgrade *u = nova_ws_upgrade_new("example.com", nonce);
    size_t n;
    size_t used;
    const uint8_t *bytes;
    assert(u != NULL);
    bytes = nova_ws_upgrade_request(u, &n);
    assert(n == sizeof(request) - 1 && memcmp(bytes, request, n) == 0);
    for (size_t i = 0; i < sizeof(response) - 2; i++) {
        int ret = nova_ws_upgrade_feed(u, (const uint8_t *)response + i, 1, &used);
        assert(used == 1);
        assert(ret == (i == sizeof(response) - 3 ? 1 : 0));
    }
    assert(nova_ws_upgrade_status(u) == 101);
    nova_ws_upgrade_free(u);
    refusal_tests();
    frame_tests();
    length_tests();
    allocation_tests();
    mutation_tests();
    wolfSSL_Cleanup();
    assert(live == 0);
    puts("websocket tests passed");
    return 0;
}
