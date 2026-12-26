#define _POSIX_C_SOURCE 200809L
#include "../components/nova/cert_internal.h"
#include "nova/bundle.h"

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
        assert(live != 0);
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

static unsigned digit(char c)
{
    if (c >= '0' && c <= '9') {
        return (unsigned)(c - '0');
    }
    assert(c >= 'a' && c <= 'f');
    return (unsigned)(c - 'a' + 10);
}

static uint8_t *unhex(const char *text, size_t *len)
{
    size_t n = strlen(text);
    uint8_t *out = malloc(n / 2 + 1);
    assert(n % 2 == 0 && out != NULL);
    for (size_t i = 0; i < n; i += 2) {
        out[i / 2] = (uint8_t)(digit(text[i]) * 16 + digit(text[i + 1]));
    }
    *len = n / 2;
    return out;
}

int main(void)
{
    FILE *f = fopen("build/server-cert-cases.txt", "r");
    char *line = NULL;
    char *fields[7];
    char *save = NULL;
    size_t cap = 0;
    size_t cert_len;
    size_t ca_len;
    uint8_t *cert;
    uint8_t *ca;
    uint8_t *changed;
    unsigned random = 0x12345678;
    size_t failures = 0;
    int64_t now;
    assert(f != NULL && getline(&line, &cap, f) > 0);
    assert(fclose(f) == 0);
    line[strcspn(line, "\n")] = '\0';
    fields[0] = strtok_r(line, "|", &save);
    for (size_t i = 1; i < 7; i++) {
        fields[i] = strtok_r(NULL, "|", &save);
        assert(fields[i] != NULL);
    }
    assert(strcmp(fields[0], "ipv4") == 0);
    cert = unhex(fields[5], &cert_len);
    ca = unhex(fields[6], &ca_len);
    changed = malloc(cert_len);
    assert(changed != NULL);
    now = (int64_t)strtoll(fields[4], NULL, 10);
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    size_t baseline = live;
    assert(nova_check_server_certificate(cert, cert_len, ca, ca_len, fields[3], now) == 0);
    nova_cert_anchor anchors[] = {{NULL, 0}, {ca, ca_len}};
    assert(nova_check_server_certificate_any(cert, cert_len, anchors, 2, fields[3], now) == 0);
    assert(nova_check_server_certificate_any(cert, cert_len, anchors, 1, fields[3], now)
        == NOVA_BUNDLE_MALFORMED);
    assert(nova_check_server_certificate_any(cert, cert_len, anchors + 1, 1, fields[3], now)
        == nova_check_server_certificate(cert, cert_len, ca, ca_len, fields[3], now));
    assert(nova_check_server_certificate_any(cert, cert_len, NULL, 0, fields[3], now)
        == NOVA_BUNDLE_MALFORMED);
    assert(nova_check_server_certificate(NULL, cert_len, ca, ca_len, fields[3], now)
        == NOVA_BUNDLE_MALFORMED);
    assert(nova_check_server_certificate(cert, 0, ca, ca_len, fields[3], now)
        == NOVA_BUNDLE_MALFORMED);
    assert(nova_check_server_certificate(cert, cert_len, NULL, ca_len, fields[3], now)
        == NOVA_BUNDLE_MALFORMED);
    assert(nova_check_server_certificate(cert, cert_len, ca, ca_len, NULL, now)
        == NOVA_BUNDLE_MALFORMED);
    assert(live == baseline);
    for (size_t nth = 1; ; nth++) {
        allocs = 0;
        did_fail = 0;
        fail_at = nth;
        int ret = nova_check_server_certificate(cert, cert_len, ca, ca_len, fields[3], now);
        fail_at = 0;
        assert(live == baseline);
        if (!did_fail) {
            assert(ret == 0);
            break;
        }
        if (ret == 0) {
            fprintf(stderr, "injected allocation %zu was accepted\n", nth);
        }
        assert(ret != 0);
        failures++;
    }
    for (size_t i = 0; i < 20000; i++) {
        memcpy(changed, cert, cert_len);
        random = random * 1664525u + 1013904223u;
        size_t pos = random % cert_len;
        size_t n = cert_len;
        if (i & 1) {
            n = pos;
        } else {
            changed[pos] ^= 1;
        }
        assert(nova_check_server_certificate(changed, n, ca, ca_len, fields[3], now) != 0);
        assert(live == baseline);
    }
    wolfSSL_Cleanup();
    assert(live == 0);
    free(changed);
    free(cert);
    free(ca);
    free(line);
    printf("server certificate tests passed: 20000 mutations, %zu allocation failures\n",
        failures);
    return 0;
}
