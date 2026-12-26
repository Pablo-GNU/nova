#define _POSIX_C_SOURCE 200809L
#include "nova/renewal_reply.h"
#include "../components/nova/cert_internal.h"
#include "cJSON.h"
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>
#include <wolfssl/wolfcrypt/sha512.h>
#include <assert.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef union allocation_header {
    max_align_t align;
    size_t size;
} allocation_header;

static size_t live_bytes;
static size_t peak_bytes;
static size_t calls;
static size_t fail_at;
static int did_fail;

static void *tracked_malloc(size_t size)
{
    allocation_header *p;
    calls++;
    if (fail_at && calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    p = malloc(sizeof(*p) + size);
    if (!p) {
        return NULL;
    }
    p->size = size;
    live_bytes += size;
    if (live_bytes > peak_bytes) {
        peak_bytes = live_bytes;
    }
    return p + 1;
}

static void tracked_free(void *ptr)
{
    allocation_header *p;
    if (!ptr) {
        return;
    }
    p = (allocation_header *)ptr - 1;
    assert(live_bytes >= p->size);
    live_bytes -= p->size;
    free(p);
}

static void *tracked_realloc(void *ptr, size_t size)
{
    allocation_header *p;
    size_t old;
    if (!ptr) {
        return tracked_malloc(size);
    }
    if (!size) {
        tracked_free(ptr);
        return NULL;
    }
    calls++;
    if (fail_at && calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    p = (allocation_header *)ptr - 1;
    old = p->size;
    p = realloc(p, sizeof(*p) + size);
    if (!p) {
        return NULL;
    }
    p->size = size;
    live_bytes = live_bytes - old + size;
    if (live_bytes > peak_bytes) {
        peak_bytes = live_bytes;
    }
    return p + 1;
}

static unsigned char hex_digit(char c)
{
    if (c >= '0' && c <= '9') {
        return (unsigned char)(c - '0');
    }
    assert(c >= 'a' && c <= 'f');
    return (unsigned char)(c - 'a' + 10);
}

static unsigned char *unhex(const char *text, size_t *len)
{
    size_t n = strlen(text);
    unsigned char *bytes = malloc(n / 2 + 1);
    assert(bytes && n % 2 == 0);
    for (size_t i = 0; i < n; i += 2) {
        bytes[i / 2] = (unsigned char)(16 * hex_digit(text[i]) + hex_digit(text[i + 1]));
    }
    *len = n / 2;
    return bytes;
}

static char *signed_json(const unsigned char *bytes, size_t len,
    const unsigned char *sig, size_t sig_len)
{
    size_t cap = 4 * (len + sig_len) + 64;
    char *text = malloc(cap);
    size_t n = 0;
    assert(text);
    n += (size_t)snprintf(text + n, cap - n, "{\"bundle\":[");
    for (size_t i = 0; i < len; i++) {
        n += (size_t)snprintf(text + n, cap - n, "%s%u", i ? "," : "", bytes[i]);
    }
    n += (size_t)snprintf(text + n, cap - n, "],\"sig\":[");
    for (size_t i = 0; i < sig_len; i++) {
        n += (size_t)snprintf(text + n, cap - n, "%s%u", i ? "," : "", sig[i]);
    }
    n += (size_t)snprintf(text + n, cap - n, "]}");
    assert(n < cap);
    return text;
}

static char *envelope(const char *type, const char *ref, const char *signed_text,
    const char *reason)
{
    cJSON *root = cJSON_CreateObject();
    cJSON *payload;
    char *text;
    assert(root);
    assert(cJSON_AddNumberToObject(root, "v", 1));
    assert(cJSON_AddStringToObject(root, "id", "reply"));
    assert(cJSON_AddStringToObject(root, "node", "core"));
    assert(cJSON_AddStringToObject(root, "ref", ref));
    assert(cJSON_AddStringToObject(root, "type", type));
    payload = cJSON_AddObjectToObject(root, "payload");
    assert(payload);
    if (signed_text) {
        assert(cJSON_AddStringToObject(payload, "bundle", signed_text));
    }
    if (reason) {
        assert(cJSON_AddStringToObject(payload, "reason", reason));
    }
    text = cJSON_PrintUnformatted(root);
    cJSON_Delete(root);
    assert(text);
    return text;
}

static void empty(const nova_renewal_result *out)
{
    nova_renewal_result zero = {0};
    assert(memcmp(out, &zero, sizeof(zero)) == 0);
}

static int parse(const char *text, size_t len, const nova_renewal_pin *pin,
    const char *nonce, int64_t now, nova_renewal_result *out)
{
    memset(out, 0xa5, sizeof(*out));
    int ret = nova_renewal_parse(text, len, "request", pin, nonce, now, out);
    if (ret != NOVA_RENEWAL_OK) {
        empty(out);
    }
    return ret;
}

static void request_test(void)
{
    WC_RNG rng;
    uint8_t key[NOVA_IDENTITY_KEY_DER_MAX];
    uint8_t spki[NOVA_IDENTITY_SPKI_DER_MAX];
    char nonce[NOVA_RENEWAL_NONCE_CAP];
    char out[2 * NOVA_RENEWAL_CSR_CAP + 1024];
    char fingerprint[NOVA_FINGERPRINT_SIZE];
    char computed[NOVA_FINGERPRINT_SIZE];
    uint8_t digest[48];
    size_t key_len;
    size_t spki_len;
    size_t csr_len;
    unsigned char *csr;
    nova_env_t env = {0, {0}, "esp-test", NULL};
    cJSON *root;
    const cJSON *payload;
    const cJSON *value;
    int found = 0;
    assert(wc_InitRng(&rng) == 0);
    assert(nova_identity_generate(&rng, key, sizeof(key), &key_len) == 0);
    assert(nova_identity_fingerprint(key, key_len, fingerprint) == 0);
    assert(nova_identity_spki(key, key_len, spki, sizeof(spki), &spki_len) == 0);
    assert(nova_renewal_nonce(&rng, nonce, sizeof(nonce)) == 0);
    assert(strlen(nonce) == 64);
    for (size_t i = 0; i < 64; i++) {
        assert((nonce[i] >= '0' && nonce[i] <= '9') ||
            (nonce[i] >= 'a' && nonce[i] <= 'f'));
    }
    assert(nova_renewal_nonce(&rng, nonce, sizeof(nonce) - 1) != 0);
    assert(nova_renewal_nonce(&rng, nonce, sizeof(nonce)) == 0);
    assert(nova_renewal_request(&rng, &env, key, key_len, nonce, out, sizeof(out)) > 0);
    root = cJSON_Parse(out);
    assert(root);
    value = cJSON_GetObjectItemCaseSensitive(root, "type");
    assert(cJSON_IsString(value) && strcmp(value->valuestring, "cert.renew") == 0);
    payload = cJSON_GetObjectItemCaseSensitive(root, "payload");
    value = cJSON_GetObjectItemCaseSensitive(payload, "nonce");
    assert(cJSON_IsString(value) && strcmp(value->valuestring, nonce) == 0);
    value = cJSON_GetObjectItemCaseSensitive(payload, "csr");
    assert(cJSON_IsString(value));
    csr = unhex(value->valuestring, &csr_len);
    for (size_t i = 0; i + spki_len <= csr_len; i++) {
        if (memcmp(csr + i, spki, spki_len) == 0) {
            assert(wc_Sha384Hash(csr + i, (word32)spki_len, digest) == 0);
            for (size_t j = 0; j < sizeof(digest); j++) {
                snprintf(computed + 2 * j, 3, "%02x", digest[j]);
            }
            assert(strcmp(computed, fingerprint) == 0);
            found = 1;
        }
    }
    assert(found && strlen(fingerprint) == 96);
    free(csr);
    cJSON_Delete(root);
    assert(nova_renewal_request(&rng, &env, key, key_len, nonce, out, 1) < 0);
    size_t baseline = live_bytes;
    for (size_t nth = 1; ; nth++) {
        calls = 0;
        did_fail = 0;
        fail_at = nth;
        int ret = nova_renewal_request(&rng, &env, key, key_len, nonce, out, sizeof(out));
        fail_at = 0;
        assert(live_bytes == baseline);
        if (!did_fail) {
            assert(ret > 0);
            break;
        }
        assert(ret < 0);
    }
    wc_FreeRng(&rng);
}

static void other_ca_test(const nova_renewal_pin *pin)
{
    FILE *f = fopen("build/bundle-cases.txt", "r");
    char *line = NULL;
    size_t cap = 0;
    int seen = 0;
    assert(f);
    while (getline(&line, &cap, f) > 0) {
        char *fields[7];
        char *save = NULL;
        size_t bytes_len;
        size_t sig_len;
        nova_bundle verified = {0};
        nova_renewal_result out;
        nova_renewal_pin bad = *pin;
        line[strcspn(line, "\n")] = '\0';
        fields[0] = strtok_r(line, "|", &save);
        if (!fields[0] || strcmp(fields[0], "noncritical_extension") != 0) {
            continue;
        }
        for (size_t i = 1; i < 7; i++) {
            fields[i] = strtok_r(NULL, "|", &save);
            assert(fields[i]);
        }
        uint8_t *bytes = unhex(fields[5], &bytes_len);
        uint8_t *sig = unhex(fields[6], &sig_len);
        int64_t now = (int64_t)strtoll(fields[4], NULL, 10);
        assert(nova_bundle_verify(bytes, bytes_len, sig, sig_len, fields[2], fields[3], now,
            &verified) == 0);
        assert(verified.ca_cert_len != pin->ca_cert_len ||
            memcmp(verified.ca_cert, pin->ca_cert, pin->ca_cert_len) != 0);
        bad.fingerprint = fields[3];
        bad.not_after = 0;
        char *signed_text = signed_json(bytes, bytes_len, sig, sig_len);
        char *text = envelope("cert.renew.result", "request", signed_text, NULL);
        assert(parse(text, strlen(text), &bad, fields[2], now, &out) ==
            NOVA_RENEWAL_PIN_MISMATCH);
        nova_renewal_anchor anchors[] = {{pin->ca_cert, pin->ca_cert_len},
            {verified.ca_cert, verified.ca_cert_len}};
        bad.anchors = anchors;
        bad.anchor_count = 2;
        assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_RENEWAL_OK);
        assert(out.anchor_index == 1);
        nova_renewal_result_free(&out);
        bad.anchor_count = 1;
        assert(parse(text, strlen(text), &bad, fields[2], now, &out) ==
            NOVA_RENEWAL_PIN_MISMATCH);
        cJSON_free(text);
        free(signed_text);
        nova_bundle_free(&verified);
        free(bytes);
        free(sig);
        seen = 1;
        break;
    }
    assert(seen && fclose(f) == 0);
    free(line);
}

static void reply_tests(void)
{
    FILE *f = fopen("build/bundle-cases.txt", "r");
    char *line = NULL;
    size_t line_cap = 0;
    char *fields[7];
    char *save = NULL;
    uint8_t *bytes;
    uint8_t *sig;
    size_t bytes_len;
    size_t sig_len;
    int64_t now;
    int64_t expiry;
    nova_bundle original = {0};
    nova_renewal_pin pin;
    nova_renewal_result out;
    DecodedCert cert;
    char *signed_text;
    char *text;
    size_t baseline;
    static const char *reasons[] = {
        "unavailable", "rate_limited", "revoked", "key_mismatch", "invalid_csr", "unknown",
        "future_reason"
    };
    assert(f && getline(&line, &line_cap, f) > 0 && fclose(f) == 0);
    line[strcspn(line, "\n")] = '\0';
    fields[0] = strtok_r(line, "|", &save);
    for (size_t i = 1; i < 7; i++) {
        fields[i] = strtok_r(NULL, "|", &save);
        assert(fields[i]);
    }
    assert(strcmp(fields[0], "valid") == 0);
    bytes = unhex(fields[5], &bytes_len);
    sig = unhex(fields[6], &sig_len);
    now = (int64_t)strtoll(fields[4], NULL, 10);
    assert(nova_bundle_verify(bytes, bytes_len, sig, sig_len, fields[2], fields[3], now,
        &original) == 0);
    assert(nova_cert_parse(&cert, original.client_cert, original.client_cert_len) == 0);
    assert(nova_cert_date_seconds(cert.afterDate, cert.afterDateLen, &expiry) == 0);
    wc_FreeDecodedCert(&cert);
    pin = (nova_renewal_pin){original.ca_cert, original.ca_cert_len, original.node_id,
        fields[3], expiry - 1, NULL, 0};
    other_ca_test(&pin);
    signed_text = signed_json(bytes, bytes_len, sig, sig_len);
    text = envelope("cert.renew.result", "request", signed_text, NULL);
    baseline = live_bytes;
    peak_bytes = baseline;
    assert(parse(text, strlen(text), &pin, fields[2], now, &out) == NOVA_RENEWAL_OK);
    printf("wrapped renewal reply: %zu bytes; parse peak heap: %zu bytes\n", strlen(text),
        peak_bytes - baseline);
    assert(out.not_after == expiry && out.anchor_index == 0 && out.signed_len == bytes_len &&
        out.signature_len == sig_len);
    assert(memcmp(out.signed_bytes, bytes, bytes_len) == 0);
    assert(memcmp(out.signature, sig, sig_len) == 0);
    assert(strcmp(out.bundle.node_id, pin.node_id) == 0);
    nova_renewal_result_free(&out);
    assert(live_bytes == baseline);
    for (size_t i = 0; i < sizeof(reasons) / sizeof(reasons[0]); i++) {
        char *reply = envelope("cert.renew.result", "request", NULL, reasons[i]);
        assert(parse(reply, strlen(reply), &pin, fields[2], now, &out) ==
            (i == 0 ? NOVA_RENEWAL_REFUSED_UNAVAILABLE : NOVA_RENEWAL_REFUSED));
        cJSON_free(reply);
    }
    char *other = envelope("heartbeat", "request", signed_text, NULL);
    assert(parse(other, strlen(other), &pin, fields[2], now, &out) == NOVA_RENEWAL_IGNORED);
    cJSON_free(other);
    other = envelope("cert.renew.result", "other", signed_text, NULL);
    assert(parse(other, strlen(other), &pin, fields[2], now, &out) == NOVA_RENEWAL_IGNORED);
    cJSON_free(other);
    other = envelope("cert.renew.result", "request", signed_text, "unavailable");
    assert(parse(other, strlen(other), &pin, fields[2], now, &out) == NOVA_BUNDLE_MALFORMED);
    cJSON_free(other);
    other = envelope("cert.renew.result", "request", NULL, NULL);
    assert(parse(other, strlen(other), &pin, fields[2], now, &out) == NOVA_BUNDLE_MALFORMED);
    cJSON_free(other);
    static const char *invalid_signed[] = {
        "{}", "{\"bundle\":[256],\"sig\":[1]}", "{\"bundle\":[01],\"sig\":[1]}",
        "{\"bundle\":[1,],\"sig\":[1]}", "{\"bundle\":[1],\"bundle\":[1],\"sig\":[1]}",
        "{\"bundle\":[1],\"sig\":[1]}x"
    };
    for (size_t i = 0; i < sizeof(invalid_signed) / sizeof(invalid_signed[0]); i++) {
        other = envelope("cert.renew.result", "request", invalid_signed[i], NULL);
        assert(parse(other, strlen(other), &pin, fields[2], now, &out) == NOVA_BUNDLE_MALFORMED);
        cJSON_free(other);
    }
    const char *escaped_nul = "{\"type\":\"cert.renew.result\",\"ref\":\"request\","
        "\"payload\":{\"bundle\":\"\\u0000\"}}";
    assert(parse(escaped_nul, strlen(escaped_nul), &pin, fields[2], now, &out) ==
        NOVA_BUNDLE_MALFORMED);
    assert(parse(text, strlen(text), &pin, "wrong", now, &out) == NOVA_BUNDLE_NONCE);
    nova_renewal_pin bad = pin;
    bad.fingerprint = "wrong";
    assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_BUNDLE_KEY);
    assert(parse(text, strlen(text), &pin, fields[2], expiry + 1, &out) == NOVA_BUNDLE_EXPIRED);
    bad = pin;
    uint8_t *other_ca = malloc(pin.ca_cert_len);
    assert(other_ca);
    memcpy(other_ca, pin.ca_cert, pin.ca_cert_len);
    other_ca[pin.ca_cert_len - 1] ^= 1;
    bad.ca_cert = other_ca;
    assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_RENEWAL_PIN_MISMATCH);
    free(other_ca);
    bad = pin;
    bad.node_id = "other";
    assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_RENEWAL_PIN_MISMATCH);
    bad = pin;
    bad.not_after = expiry;
    assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_RENEWAL_PIN_MISMATCH);
    bad.not_after++;
    assert(parse(text, strlen(text), &bad, fields[2], now, &out) == NOVA_RENEWAL_PIN_MISMATCH);
    assert(parse(text, strlen(text) - 1, &pin, fields[2], now, &out) == NOVA_BUNDLE_MALFORMED);
    assert(parse(text, NOVA_RENEWAL_REPLY_MAX + 1, &pin, fields[2], now, &out) ==
        NOVA_BUNDLE_MALFORMED);
    size_t text_len = strlen(text);
    char saved = text[text_len / 2];
    text[text_len / 2] = '\0';
    assert(parse(text, text_len, &pin, fields[2], now, &out) == NOVA_BUNDLE_MALFORMED);
    text[text_len / 2] = saved;
    sig[0] ^= 1;
    other = signed_json(bytes, bytes_len, sig, sig_len);
    char *invalid = envelope("cert.renew.result", "request", other, NULL);
    assert(parse(invalid, strlen(invalid), &pin, fields[2], now, &out) == NOVA_BUNDLE_SIGNATURE);
    cJSON_free(invalid);
    free(other);
    sig[0] ^= 1;
    unsigned state = 0x12345678u;
    for (size_t i = 0; i < 20000; i++) {
        state = state * 1664525u + 1013904223u;
        size_t pos = state % text_len;
        char old = text[pos];
        text[pos] ^= 1;
        int ret = parse(text, text_len, &pin, fields[2], now, &out);
        if (ret == NOVA_RENEWAL_OK) {
            assert(out.signed_len == bytes_len && out.signature_len == sig_len);
            assert(memcmp(out.signed_bytes, bytes, bytes_len) == 0);
            assert(memcmp(out.signature, sig, sig_len) == 0);
            nova_renewal_result_free(&out);
        }
        text[pos] = old;
    }
    assert(live_bytes == baseline);
    for (size_t nth = 1; ; nth++) {
        calls = 0;
        did_fail = 0;
        fail_at = nth;
        int ret = parse(text, text_len, &pin, fields[2], now, &out);
        fail_at = 0;
        if (ret == NOVA_RENEWAL_OK) {
            assert(out.signed_len == bytes_len && memcmp(out.signed_bytes, bytes, bytes_len) == 0);
            nova_renewal_result_free(&out);
        }
        assert(live_bytes == baseline);
        if (!did_fail) {
            assert(ret == NOVA_RENEWAL_OK);
            break;
        }
    }
    cJSON_free(text);
    free(signed_text);
    nova_bundle_free(&original);
    free(bytes);
    free(sig);
    free(line);
}

int main(void)
{
    cJSON_Hooks hooks = {tracked_malloc, tracked_free};
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    cJSON_InitHooks(&hooks);
    request_test();
    reply_tests();
    cJSON_InitHooks(NULL);
    wolfSSL_Cleanup();
    assert(live_bytes == 0);
    puts("renewal reply tests passed: 20000 corruptions and allocation failures");
    return 0;
}
