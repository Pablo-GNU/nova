#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "nova/frame.h"
#include "nova/reader.h"
#include "nova/proto.h"

static int build(int which, char *out, size_t cap, const nova_env_t *e) {
    switch (which) {
    case 0: return nova_build_hello(out, cap, e, "v\"\n\xC3\xB1", 13);
    case 1: return nova_build_heartbeat(out, cap, e, UINT64_MAX);
    case 2: return nova_build_voice_set(out, cap, e, true);
    case 3: return nova_build_listen_start(out, cap, e, 1234);
    case 4: return nova_build_listen_cancel(out, cap, e, UINT32_MAX);
    case 5: return nova_build_speak_cancel(out, cap, e, 12);
    default: return nova_build_speak_done(out, cap, e, 13);
    }
}
static void test_renew_builder(void)
{
    const uint8_t csr[] = {0, 0xab, 0xff};
    const nova_env_t env = {0, {0}, "node", NULL};
    char output[256];
    int length = nova_build_cert_renew(output, sizeof(output), &env, csr, sizeof(csr), "n\"x");
    assert(length > 0);
    assert(strstr(output, "\"type\":\"cert.renew\""));
    assert(strstr(output, "\"payload\":{\"csr\":\"00abff\",\"nonce\":\"n\\\"x\"}"));
    assert(nova_build_cert_renew(output, (size_t)length, &env, csr, sizeof(csr), "n\"x") == -1);
    assert(nova_build_cert_renew(output, sizeof(output), &env, NULL, 1, "nonce") == -1);
}

static void test_trust_builder(void)
{
    const nova_env_t env = {0, {0}, "node", NULL};
    char fingerprint[97];
    char out[512];
    memset(fingerprint, 'a', 96);
    fingerprint[96] = 0;
    int n = nova_build_trust_update_result(out, sizeof(out), &env, fingerprint, true, NULL);
    assert(n > 0);
    assert(strstr(out, "\"type\":\"trust.update.result\""));
    assert(strstr(out, "\"ok\":true"));
    assert(!strstr(out, "\"reason\""));
    assert(nova_build_trust_update_result(out, (size_t)n, &env, fingerprint, true, NULL) < 0);
    assert(nova_build_trust_update_result(out, sizeof(out), &env, fingerprint, false,
        "invalid") > 0);
    assert(strstr(out, "\"ok\":false,\"reason\":\"invalid\""));
    assert(nova_build_trust_update_result(out, sizeof(out), &env, fingerprint, false,
        "storage") > 0);
    assert(nova_build_trust_update_result(out, sizeof(out), &env, fingerprint, false,
        "other") < 0);
    fingerprint[0] = 'A';
    assert(nova_build_trust_update_result(out, sizeof(out), &env, fingerprint, true, NULL) < 0);
}

static void test_style(void)
{
    nova_env_t env = {0, {0}, "node", NULL};
    char out[256];
    int n = nova_build_style_get(out, sizeof out, &env);
    assert(n > 0 && strstr(out, "\"type\":\"control.style.get\""));
    assert(strstr(out, "\"payload\":{}"));
    assert(nova_build_style_get(out, (size_t)n, &env) == -1);
    n = nova_build_style_set(out, sizeof out, &env, NOVA_STYLE_GENTLEMAN);
    assert(n > 0 && strstr(out, "\"payload\":{\"avatar\":\"gentleman\"}"));
    assert(nova_build_style_set(out, sizeof out, &env, NOVA_STYLE_PABLO) > 0);
    assert(strstr(out, "\"avatar\":\"pablo\""));
    assert(nova_build_style_set(out, sizeof out, &env, NOVA_STYLE_UNKNOWN) == -1);
}

static void test_quiet(void)
{
    nova_env_t env = {0, {0}, "n\"", NULL};
    char out[256];
    int n = nova_build_quiet_get(out, sizeof(out), &env);
    assert(n > 0);
    assert(!strcmp(out, "{\"v\":1,\"id\":\"00000000000000000000000000\","
        "\"node\":\"n\\\"\",\"ref\":null,\"type\":\"control.quiet.get\",\"payload\":{}}"));
    assert(nova_build_quiet_get(out, (size_t)n, &env) == -1);
    n = nova_build_quiet_set(out, sizeof(out), &env, true);
    assert(n > 0);
    assert(!strcmp(out, "{\"v\":1,\"id\":\"00000000000000000000000000\","
        "\"node\":\"n\\\"\",\"ref\":null,\"type\":\"control.quiet.set_manual\","
        "\"payload\":{\"targets\":[{\"device\":\"n\\\"\"}],\"on\":true}}"));
    assert(nova_build_quiet_set(out, (size_t)n, &env, true) == -1);
    assert(nova_build_quiet_set(out, sizeof(out), &env, false) > 0);
    assert(strstr(out, "\"on\":false"));
}

static void test_proto(void) {
    test_quiet();
    test_style();
    nova_env_t e = { 0, {0}, "n\"\n\t\x01\xC3\xB1", "ref\\" };
    char id[27], next[27], out[2048], exact[2048];
    assert(nova_ulid(id, 0, e.random) == 0);
    assert(strcmp(id, "00000000000000000000000000") == 0);
    assert(nova_ulid(next, 1, e.random) == 0 && strlen(next) == 26 && strcmp(id, next) < 0);
    assert(nova_ulid(next, UINT64_C(1) << 48, e.random) == -1);
    for (int i = 0; i < 7; ++i) {
        int n = build(i, out, sizeof out, &e);
        assert(n > 0 && (size_t)n == strlen(out));
        memset(exact, 'X', sizeof exact);
        assert(build(i, exact, (size_t)n + 1, &e) == n);
        assert(exact[n+1] == 'X' && strcmp(out, exact) == 0);
        memset(exact, 'X', sizeof exact);
        assert(build(i, exact, (size_t)n, &e) == -1 && exact[n] == 'X');
        assert(strstr(out, "n\\\"\\n\\t\\u0001\xC3\xB1"));
    }
    e.node = "\xC0\x80"; assert(build(1, out, sizeof out, &e) == -1);
    e.node = "\xED\xA0\x80"; assert(build(1, out, sizeof out, &e) == -1);
    e.node = "\xF4\x90\x80\x80"; assert(build(1, out, sizeof out, &e) == -1);
    e.node = "\xE2\x82"; assert(build(1, out, sizeof out, &e) == -1);
    e.node = "ok"; e.ref = "\xFF"; assert(build(1, out, sizeof out, &e) == -1);
    e.ref = NULL; assert(nova_build_hello(out, sizeof out, &e, "\xFF", 1) == -1);
    assert(nova_build_hello(out, sizeof out, &e, "v", -1) == -1);
}
static void test_frames(void) {
    uint8_t bytes[12], vector[] = {1,1,1,2,3,4,0,0,0,0,42,43};
    const uint8_t payload[] = {42,43};
    nova_frame_t f = {1, 1, 0x01020304, 0, payload, 2}, decoded;
    size_t n = 0;
    assert(nova_frame_encode(&f, bytes, sizeof bytes, 4096, &n) == 0);
    assert(n == sizeof vector && memcmp(bytes, vector, n) == 0);
    assert(nova_frame_decode(bytes, n, 4096, &decoded) == 0);
    nova_stream_t stream;
    nova_stream_init(&stream, f.stream_id);
    assert(nova_stream_frame(&stream, &decoded) == 0);
    assert(nova_stream_finish(&stream) == 0);
    assert(nova_stream_frame(&stream, &decoded) != 0);
    nova_stream_init(&stream, 8);
    assert(nova_stream_frame(&stream, &decoded) != 0);
    nova_stream_init(&stream, f.stream_id);
    decoded.seq = 1; assert(nova_stream_frame(&stream, &decoded) != 0);
    decoded.seq = 0; decoded.payload_len = 1; assert(nova_stream_frame(&stream, &decoded) != 0);
    assert(nova_stream_finish(&stream) != 0);
    /* Exact vectors from nova-proto/tests/frame.rs. */
    const uint8_t xy[] = {'x', 'y'};
    const uint8_t rust_audio[] = {1,0,1,2,3,4,10,11,12,13,'x','y'};
    const uint8_t rust_blob[] = {2,1,0,0,0,1,0,0,0,0};
    nova_frame_t audio = {1, 0, 0x01020304, 0x0a0b0c0d, xy, 2};
    nova_frame_t blob = {2, 1, 1, 0, NULL, 0};
    assert(nova_frame_encode(&audio, bytes, sizeof bytes, 4096, &n) == 0 && n == sizeof rust_audio && memcmp(bytes, rust_audio, n) == 0);
    assert(nova_frame_encode(&blob, bytes, sizeof bytes, 4096, &n) == 0 && n == sizeof rust_blob && memcmp(bytes, rust_blob, n) == 0);
}
static void test_reader(void) {
    char storage[4096]; nova_reader_t reader; size_t n;
    nova_reader_init(&reader, storage, sizeof storage);
    assert(nova_reader_start(&reader) == 0);
    for (size_t i = 0; i < sizeof storage; ++i) assert(nova_reader_feed(&reader, "a", 1) == 0);
    assert(nova_reader_end(&reader, &n) == NOVA_READER_MESSAGE && n == sizeof storage);
    assert(nova_reader_start(&reader) == 0);
    for (size_t i = 0; i < sizeof storage + 1; ++i) assert(nova_reader_feed(&reader, "a", 1) == 0);
    assert(nova_reader_end(&reader, &n) == NOVA_READER_OVERSIZED);
    assert(nova_reader_start(&reader) == 0);
    for (int i = 0; i < 1048576; ++i) assert(nova_reader_feed(&reader, "a", 1) == 0);
    assert(nova_reader_end(&reader, &n) == NOVA_READER_OVERSIZED);
    assert(nova_reader_start(&reader) == 0);
    assert(nova_reader_feed(&reader, "ok", 2) == 0);
    assert(nova_reader_end(&reader, &n) == NOVA_READER_MESSAGE && n == 2 && memcmp(storage, "ok", 2) == 0);
}
int main(void) { test_trust_builder(); test_renew_builder(); test_proto(); test_frames(); test_reader(); puts("host tests passed"); return 0; }
