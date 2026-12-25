#define _POSIX_C_SOURCE 200809L
#include "nova/bundle.h"
#include "../components/nova/cert_internal.h"
#include "cJSON.h"

#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>

#include <assert.h>
#include <execinfo.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static size_t alloc_calls;
static size_t fail_at;
static size_t live;
static int did_fail;
static int failed_self_signature;

static void classify_failure(void)
{
    void *frames[32];
    int count = backtrace(frames, 32);
    char **names = backtrace_symbols(frames, count);
    int verify = 0;
    int confirm = 0;
    int parse = 0;
    assert(names != NULL);
    for (int i = 0; i < count; i++) {
        verify |= strstr(names[i], "wc_MlDsaKey_VerifyCtx") != NULL;
        confirm |= strstr(names[i], "ConfirmSignature") != NULL;
        parse |= strstr(names[i], "wc_ParseCert") != NULL;
    }
    free(names);
    failed_self_signature = verify && confirm && parse;
}

static void *tracked_malloc(size_t size)
{
    void *p;
    alloc_calls++;
    if (fail_at && alloc_calls == fail_at) {
        did_fail = 1;
        classify_failure();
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
        assert(live > 0);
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
    alloc_calls++;
    if (fail_at && alloc_calls == fail_at) {
        did_fail = 1;
        classify_failure();
        return NULL;
    }
    return realloc(p, size);
}

static void assert_empty(const nova_bundle *out)
{
    assert(out->node_id == NULL);
    assert(out->core_addrs == NULL);
    assert(out->core_addrs_count == 0);
    assert(out->ca_cert == NULL);
    assert(out->ca_cert_len == 0);
    assert(out->client_cert == NULL);
    assert(out->client_cert_len == 0);
}

static unsigned char digit(char c)
{
    if (c >= '0' && c <= '9') {
        return (unsigned char)(c - '0');
    }
    assert(c >= 'a' && c <= 'f');
    return (unsigned char)(c - 'a' + 10);
}

static unsigned char *unhex(const char *s, size_t *len)
{
    size_t n = strlen(s);
    unsigned char *out;
    assert(n % 2 == 0);
    out = malloc(n / 2 + 1);
    assert(out != NULL);
    for (size_t i = 0; i < n; i += 2) {
        out[i / 2] = (unsigned char)(digit(s[i]) * 16 + digit(s[i + 1]));
    }
    *len = n / 2;
    return out;
}

static void arguments(void)
{
    const uint8_t bytes[] = "{}";
    const uint8_t sig[] = {0};
    const char fingerprint[97] = {0};
    nova_bundle out = {0};
    assert(nova_bundle_verify(NULL, 2, sig, sizeof(sig), NULL, fingerprint, 0, &out)
        == NOVA_BUNDLE_MALFORMED);
    assert_empty(&out);
    assert(nova_bundle_verify(bytes, 0, sig, sizeof(sig), NULL, fingerprint, 0, &out)
        == NOVA_BUNDLE_MALFORMED);
    assert_empty(&out);
    assert(nova_bundle_verify(bytes, NOVA_BUNDLE_MAX_SIZE + 1, sig, sizeof(sig), NULL,
        fingerprint, 0, &out) == NOVA_BUNDLE_MALFORMED);
    assert_empty(&out);
    assert(nova_bundle_verify(bytes, 2, NULL, 0, NULL, fingerprint, 0, &out)
        == NOVA_BUNDLE_MALFORMED);
    assert_empty(&out);
    assert(nova_bundle_verify(bytes, 2, sig, sizeof(sig), NULL, NULL, 0, &out)
        == NOVA_BUNDLE_MALFORMED);
    assert_empty(&out);
    assert(nova_bundle_verify(bytes, 2, sig, sizeof(sig), NULL, fingerprint, 0, NULL)
        == NOVA_BUNDLE_MALFORMED);
    nova_bundle_free(&out);
    nova_bundle_free(NULL);
}

static unsigned next_random(unsigned *state)
{
    *state = *state * 1664525u + 1013904223u;
    return *state;
}

static void assert_same(const nova_bundle *a, const nova_bundle *b)
{
    assert(a->node_id != NULL && b->node_id != NULL);
    assert(strcmp(a->node_id, b->node_id) == 0);
    assert(a->core_addrs_count == b->core_addrs_count);
    assert(a->core_addrs != NULL && b->core_addrs != NULL);
    for (size_t i = 0; i < a->core_addrs_count; i++) {
        assert(strcmp(a->core_addrs[i], b->core_addrs[i]) == 0);
    }
    assert(a->ca_cert_len == b->ca_cert_len);
    assert(a->ca_cert != NULL && b->ca_cert != NULL);
    assert(memcmp(a->ca_cert, b->ca_cert, a->ca_cert_len) == 0);
    assert(a->client_cert_len == b->client_cert_len);
    assert(a->client_cert != NULL && b->client_cert != NULL);
    assert(memcmp(a->client_cert, b->client_cert, a->client_cert_len) == 0);
}

static void allocation_tests(const unsigned char *bundle, size_t bundle_len,
    const unsigned char *sig, size_t sig_len, const char *nonce, const char *fp,
    int64_t now, int expected)
{
    nova_bundle reference = {0};
    size_t tolerated = 0;
    size_t baseline;
    assert(nova_bundle_verify(bundle, bundle_len, sig, sig_len, nonce, fp, now,
        &reference) == expected);
    baseline = live;
    for (size_t nth = 1; ; nth++) {
        nova_bundle out = {0};
        int ret;
        alloc_calls = 0;
        did_fail = 0;
        failed_self_signature = 0;
        fail_at = nth;
        ret = nova_bundle_verify(bundle, bundle_len, sig, sig_len, nonce, fp, now, &out);
        fail_at = 0;
        if (ret == 0) {
            assert(expected == 0);
            assert_same(&out, &reference);
            if (did_fail) {
                /* ParseCertRelative uses ConfirmSelfSignature only to classify
                 * the CA; bundle and leaf signatures are verified independently. */
                assert(failed_self_signature);
                tolerated++;
            }
            nova_bundle_free(&out);
        } else {
            assert_empty(&out);
            assert(did_fail || expected != 0);
        }
        assert(live == baseline);
        if (!did_fail) {
            assert(ret == expected);
            break;
        }
    }
    if (expected == 0) {
        assert(tolerated == 2);
    } else {
        assert(tolerated == 0);
    }
    nova_bundle_free(&reference);
}

static void fixture_tests(void)
{
    FILE *f = fopen("build/bundle-cases.txt", "r");
    char *line = NULL;
    char *save = NULL;
    char *field[7];
    size_t line_cap = 0;
    size_t bundle_len;
    size_t sig_len;
    size_t baseline;
    unsigned char *bundle;
    unsigned char *sig;
    unsigned char *mutated;
    unsigned char *cert;
    char *cert_hex;
    unsigned state = 0x12345678u;
    nova_bundle out = {0};
    int64_t now;
    assert(f != NULL);
    assert(getline(&line, &line_cap, f) > 0);
    assert(fclose(f) == 0);
    line[strcspn(line, "\n")] = '\0';
    field[0] = strtok_r(line, "|", &save);
    for (size_t i = 1; i < 7; i++) {
        field[i] = strtok_r(NULL, "|", &save);
        assert(field[i] != NULL);
    }
    assert(strcmp(field[0], "valid") == 0);
    bundle = unhex(field[5], &bundle_len);
    sig = unhex(field[6], &sig_len);
    now = (int64_t)strtoll(field[4], NULL, 10);
    baseline = live;
    assert(nova_bundle_verify(bundle, bundle_len, sig, sig_len, field[2], field[3], now, &out)
        == 0);
    nova_bundle before = {0};
    assert(nova_bundle_verify(bundle, bundle_len, sig, sig_len, field[2], field[3], 0, &before)
        == NOVA_BUNDLE_NOT_YET_VALID);
    assert_empty(&before);
    mutated = malloc(bundle_len + 1);
    cert = malloc(out.client_cert_len);
    assert(mutated != NULL && cert != NULL);
    memcpy(mutated, bundle, bundle_len);
    mutated[bundle_len] = '\0';
    cert_hex = strstr((char *)mutated, "\"client_cert\":\"");
    assert(cert_hex != NULL);
    cert_hex += strlen("\"client_cert\":\"");
    for (size_t i = 0; i < 20000; i++) {
        nova_bundle rejected = {0};
        size_t pos = next_random(&state) % bundle_len;
        size_t length = bundle_len;
        if (i & 1) {
            length = pos;
        } else {
            mutated[pos] ^= 1;
        }
        assert(nova_bundle_verify(mutated, length, sig, sig_len, field[2], field[3], now,
            &rejected) != 0);
        assert_empty(&rejected);
        if (!(i & 1)) {
            mutated[pos] ^= 1;
        }
        pos = next_random(&state) % (out.client_cert_len * 2);
        cert_hex[pos] = cert_hex[pos] == '0' ? '1' : '0';
        assert(nova_bundle_verify(mutated, bundle_len, sig, sig_len, field[2], field[3], now,
            &rejected) != 0);
        assert_empty(&rejected);
        cert_hex[pos] = (char)bundle[(unsigned char *)cert_hex - mutated + pos];
        memcpy(cert, out.client_cert, out.client_cert_len);
        pos = next_random(&state) % out.client_cert_len;
        length = out.client_cert_len;
        if (i & 1) {
            length = pos;
        } else {
            cert[pos] ^= 1;
        }
        assert(nova_check_client_certificate(cert, length, out.ca_cert, out.ca_cert_len,
            out.node_id, "control", field[3], now) != 0);
    }
    free(cert);
    free(mutated);
    nova_bundle_free(&out);
    assert(live == baseline);
    allocation_tests(bundle, bundle_len, sig, sig_len, field[2], field[3], now, 0);
    assert(live == baseline);
    free(bundle);
    free(sig);
    free(line);
}

static void rejected_allocation_tests(void)
{
    static const char *const names[] = {
        "other_ca", "server_cert", "different_id", "other_device", "after"
    };
    int seen[5] = {0};
    FILE *f = fopen("build/bundle-cases.txt", "r");
    char *line = NULL;
    size_t cap = 0;
    assert(f != NULL);
    while (getline(&line, &cap, f) > 0) {
        char *fields[7];
        char *save = NULL;
        size_t selected = 5;
        size_t bundle_len;
        size_t sig_len;
        unsigned char *bundle;
        unsigned char *sig;
        line[strcspn(line, "\n")] = '\0';
        fields[0] = strtok_r(line, "|", &save);
        assert(fields[0] != NULL);
        for (size_t i = 0; i < 5; i++) {
            if (strcmp(fields[0], names[i]) == 0) {
                selected = i;
                break;
            }
        }
        if (selected == 5) {
            continue;
        }
        assert(!seen[selected]);
        seen[selected] = 1;
        for (size_t i = 1; i < 7; i++) {
            fields[i] = strtok_r(NULL, "|", &save);
            assert(fields[i] != NULL);
        }
        bundle = unhex(fields[5], &bundle_len);
        sig = unhex(fields[6], &sig_len);
        int expected = atoi(fields[1]);
        assert(expected < 0);
        allocation_tests(bundle, bundle_len, sig, sig_len, fields[2], fields[3],
            (int64_t)strtoll(fields[4], NULL, 10), expected);
        free(bundle);
        free(sig);
    }
    assert(!ferror(f));
    assert(fclose(f) == 0);
    for (size_t i = 0; i < 5; i++) {
        assert(seen[i]);
    }
    free(line);
}

int main(void)
{
    cJSON_Hooks hooks = {tracked_malloc, tracked_free};
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    cJSON_InitHooks(&hooks);
    arguments();
    fixture_tests();
    rejected_allocation_tests();
    cJSON_InitHooks(NULL);
    wolfSSL_Cleanup();
    assert(live == 0);
    puts("bundle tests passed: 20000 mutations per category and allocation failures");
    return 0;
}
