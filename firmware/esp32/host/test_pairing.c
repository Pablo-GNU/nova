#include "nova/pairing.h"
#include "cJSON.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wolfssl/ssl.h>

static size_t allocs;
static size_t fail_at;
static size_t live;
static int failed;

static void *test_malloc(size_t n)
{
    void *p;
    allocs++;
    if (fail_at && allocs == fail_at) {
        failed = 1;
        return NULL;
    }
    p = malloc(n);
    if (p) {
        live++;
    }
    return p;
}

static void test_free(void *p)
{
    if (p) {
        assert(live);
        live--;
        free(p);
    }
}

static void *test_realloc(void *p, size_t n)
{
    if (!p) {
        return test_malloc(n);
    }
    if (!n) {
        test_free(p);
        return NULL;
    }
    allocs++;
    if (fail_at && allocs == fail_at) {
        failed = 1;
        return NULL;
    }
    return realloc(p, n);
}

static nova_pairing *fresh(nova_pairing_config *cfg)
{
    nova_pairing *p = nova_pairing_new(cfg);
    assert(p != NULL);
    return p;
}

static void drain(nova_pairing *p)
{
    size_t n;
    (void)nova_pairing_output(p, &n);
    nova_pairing_sent(p, n);
}

static void bound_test(void)
{
    const char expected[] = "{\"t\":\"already_bound\",\"core\":\"core\","
        "\"cert_fingerprint\":\"cert\"}\n";
    nova_pairing *p = nova_pairing_new_bound("core", "cert");
    const uint8_t *output;
    size_t len;
    assert(p != NULL);
    output = nova_pairing_output(p, &len);
    assert(output != NULL && len == sizeof(expected) - 1);
    assert(memcmp(output, expected, len) == 0);
    nova_pairing_sent(p, 1);
    output = nova_pairing_output(p, &len);
    assert(len == sizeof(expected) - 2 && memcmp(output, expected + 1, len) == 0);
    nova_pairing_sent(p, len);
    assert(nova_pairing_state(p) == NOVA_PAIR_BOUND);
    assert(nova_pairing_receive(p, (const uint8_t *)"x", 1, 0) < 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
    nova_pairing_free(p);
}

static void hello_test(nova_pairing_config *cfg)
{
    nova_pairing *p;
    const uint8_t *out;
    size_t n;
    char *text;
    cJSON *root;
    const cJSON *v;
    char expected[1024];
    cfg->name = "q\"\\\n\xc3\xb1";
    p = fresh(cfg);
    out = nova_pairing_output(p, &n);
    text = malloc(n + 1);
    assert(text != NULL);
    memcpy(text, out, n);
    text[n] = '\0';
    root = cJSON_Parse(text);
    assert(root != NULL);
    v = cJSON_GetObjectItemCaseSensitive(root, "name");
    assert(cJSON_IsString(v) && strcmp(v->valuestring, cfg->name) == 0);
    const char *fp = cJSON_GetObjectItemCaseSensitive(root, "fingerprint")->valuestring;
    const char *nonce = cJSON_GetObjectItemCaseSensitive(root, "nonce")->valuestring;
    assert(strlen(fp) == 96 && strlen(nonce) == 64);
    int len = snprintf(expected, sizeof(expected),
        "{\"t\":\"hello\",\"name\":\"q\\\"\\\\\\n\xc3\xb1\",\"os\":\"linux\","
        "\"user\":\"test\",\"app\":\"control\",\"fingerprint\":\"%s\",\"nonce\":\"%s\"}\n",
        fp, nonce);
    assert(len > 0 && (size_t)len == n && memcmp(text, expected, n) == 0);
    cJSON_Delete(root);
    free(text);
    nova_pairing_free(p);
    cfg->name = "esp-test";
    char too_long[66];
    memset(too_long, 'x', 65);
    too_long[65] = '\0';
    cfg->name = too_long;
    assert(nova_pairing_new(cfg) == NULL);
    cfg->name = "esp-test";
}

static void protocol_test(nova_pairing_config *cfg)
{
    static const char request[] = "{\"t\":\"csr_request\"}\n";
    static const char twice[] = "{\"t\":\"csr_request\"}\n{\"t\":\"csr_request\"}\n";
    nova_pairing *p = fresh(cfg);
    drain(p);
    for (size_t i = 0; i < sizeof(request) - 1; i++) {
        assert(nova_pairing_receive(p, (const uint8_t *)request + i, 1, 0) == 0);
    }
    assert(nova_pairing_state(p) == NOVA_PAIR_WAIT_BUNDLE);
    assert(nova_pairing_result(p) == NULL);
    drain(p);
    assert(nova_pairing_receive(p, (const uint8_t *)request, sizeof(request) - 1, 0) == 0);
    nova_pairing_free(p);
    p = fresh(cfg);
    assert(nova_pairing_receive(p, (const uint8_t *)twice, sizeof(twice) - 1, 0) == 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_WAIT_BUNDLE);
    assert(nova_pairing_receive(p, (const uint8_t *)twice, sizeof(twice) - 1, 0) == 0);
    assert(nova_pairing_receive(p, (const uint8_t *)request, sizeof(request) - 1, 0) < 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
    nova_pairing_free(p);
    p = fresh(cfg);
    unsigned seed = 7;
    size_t off = 0;
    while (off < sizeof(request) - 1) {
        seed = seed * 1664525u + 1013904223u;
        size_t chunk = seed % 7 + 1;
        if (chunk > sizeof(request) - 1 - off) {
            chunk = sizeof(request) - 1 - off;
        }
        assert(nova_pairing_receive(p, (const uint8_t *)request + off, chunk, 0) == 0);
        off += chunk;
    }
    assert(nova_pairing_state(p) == NOVA_PAIR_WAIT_BUNDLE);
    nova_pairing_free(p);
    p = fresh(cfg);
    char nested[256];
    size_t nested_len = 0;
    const char prefix[] = "{\"t\":\"csr_request\",\"unused\":";
    memcpy(nested, prefix, sizeof(prefix) - 1);
    nested_len = sizeof(prefix) - 1;
    for (size_t i = 0; i < 40; i++) {
        nested[nested_len++] = '[';
    }
    nested[nested_len++] = '0';
    for (size_t i = 0; i < 40; i++) {
        nested[nested_len++] = ']';
    }
    nested[nested_len++] = '}';
    nested[nested_len++] = '\n';
    assert(nova_pairing_receive(p, (const uint8_t *)nested, nested_len, 0) == 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_WAIT_BUNDLE);
    nova_pairing_free(p);
    p = fresh(cfg);
    const char early[] = "{\"t\":\"bundle\"}\n";
    assert(nova_pairing_receive(p, (const uint8_t *)early, sizeof(early) - 1, 0) < 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
    nova_pairing_free(p);
    p = fresh(cfg);
    const char unknown[] = "{\"t\":\"unknown\"}\n";
    assert(nova_pairing_receive(p, (const uint8_t *)unknown, sizeof(unknown) - 1, 0) < 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
    nova_pairing_free(p);
    p = fresh(cfg);
    uint8_t *big = malloc(NOVA_PAIR_LINE_MAX + 1);
    assert(big != NULL);
    memset(big, 'x', NOVA_PAIR_LINE_MAX + 1);
    assert(nova_pairing_receive(p, big, NOVA_PAIR_LINE_MAX + 1, 0) < 0);
    assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
    free(big);
    nova_pairing_free(p);
}

static void allocation_test(nova_pairing_config *cfg)
{
    size_t baseline = live;
    for (size_t nth = 1; ; nth++) {
        nova_pairing *p;
        allocs = 0;
        failed = 0;
        fail_at = nth;
        p = nova_pairing_new(cfg);
        if (p) {
            static const char request[] = "{\"t\":\"csr_request\"}\n";
            (void)nova_pairing_receive(p, (const uint8_t *)request, sizeof(request) - 1, 0);
            if (nova_pairing_state(p) == NOVA_PAIR_WAIT_BUNDLE) {
                static const char invalid[] =
                    "{\"t\":\"bundle\",\"bundle\":\"00\",\"sig\":\"00\"}\n";
                (void)nova_pairing_receive(p, (const uint8_t *)invalid, sizeof(invalid) - 1, 0);
            }
            assert(nova_pairing_state(p) != NOVA_PAIR_COMMIT);
            nova_pairing_free(p);
        }
        fail_at = 0;
        assert(live == baseline);
        if (!failed) {
            break;
        }
    }
}

static void mutation_test(nova_pairing_config *cfg)
{
    const char base[] = "{\"t\":\"unknown\"}\n";
    unsigned random = 0x12345678;
    for (size_t i = 0; i < 20000; i++) {
        char text[sizeof(base)];
        nova_pairing *p = fresh(cfg);
        memcpy(text, base, sizeof(base));
        random = random * 1664525u + 1013904223u;
        size_t pos = random % (sizeof(base) - 2);
        text[pos] ^= 0x40;
        (void)nova_pairing_receive(p, (const uint8_t *)text, sizeof(base) - 1, 0);
        assert(nova_pairing_state(p) == NOVA_PAIR_FAILED);
        nova_pairing_free(p);
    }
}

int main(void)
{
    cJSON_Hooks hooks = {test_malloc, test_free};
    WC_RNG rng;
    uint8_t *key = malloc(NOVA_IDENTITY_KEY_DER_MAX);
    size_t key_len;
    assert(key != NULL);
    assert(wolfSSL_SetAllocators(test_malloc, test_free, test_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    assert(wc_InitRng(&rng) == 0);
    assert(nova_identity_generate(&rng, key, NOVA_IDENTITY_KEY_DER_MAX, &key_len) == 0);
    cJSON_InitHooks(&hooks);
    nova_pairing_config cfg = {"esp-test", "linux", "test", key, key_len, &rng};
    bound_test();
    hello_test(&cfg);
    protocol_test(&cfg);
    allocation_test(&cfg);
    mutation_test(&cfg);
    cJSON_InitHooks(NULL);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    assert(live == 0);
    memset(key, 0, NOVA_IDENTITY_KEY_DER_MAX);
    free(key);
    puts("pairing tests passed");
    return 0;
}
