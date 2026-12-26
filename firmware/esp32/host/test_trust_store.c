#define _POSIX_C_SOURCE 200809L
#include "nova/trust_store.h"
#include "nova/trust_offer.h"
#include "nova/trust_message.h"
#include "trust_service.h"
#include "identity_store.h"
#include "ui/bound_record.h"
#include "ui/record.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/sha512.h>
#include <wolfssl/wolfcrypt/hash.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

static unsigned digit(char c)
{
    assert((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'));
    return (unsigned)(c <= '9' ? c - '0' : c - 'a' + 10);
}

static uint8_t *read_hex(FILE *f, size_t *len)
{
    char *line = NULL;
    size_t cap = 0;
    ssize_t n = getline(&line, &cap, f);
    assert(n > 0 && line[n - 1] == '\n' && (n - 1) % 2 == 0);
    *len = (size_t)(n - 1) / 2;
    uint8_t *out = malloc(*len);
    assert(out);
    for (size_t i = 0; i < *len; i++) {
        out[i] = (uint8_t)(digit(line[i * 2]) * 16 + digit(line[i * 2 + 1]));
    }
    free(line);
    return out;
}

static uint8_t test_bound[65536], test_record[NOVA_TRUST_RECORD_MAX];
static size_t test_bound_len, test_record_len;
static int test_writes, test_fail, test_load_error, test_bound_error, test_corrupt;
static int fail_crypto;

int __real_wc_MlDsaKey_Init(wc_MlDsaKey *key, void *heap, int dev_id);
int __wrap_wc_MlDsaKey_Init(wc_MlDsaKey *key, void *heap, int dev_id)
{
    if (fail_crypto) {
        return MEMORY_E;
    }
    return __real_wc_MlDsaKey_Init(key, heap, dev_id);
}
static uint64_t test_minor = 17;
static char sent[512];

int identity_store_load(unsigned type, uint8_t *out, size_t cap, size_t *len)
{
    if (type == IDENTITY_TRUST && test_load_error == 2) {
        return IDENTITY_PARTITION_ABSENT;
    }
    if (type == IDENTITY_TRUST && test_corrupt) {
        return IDENTITY_CORRUPT;
    }
    if ((type == IDENTITY_TRUST && test_load_error) ||
        (type == RECORD_BOUND && test_bound_error)) {
        return IDENTITY_ERROR;
    }
    const uint8_t *data = type == RECORD_BOUND ? test_bound : test_record;
    size_t n = type == RECORD_BOUND ? test_bound_len : test_record_len;
    if (!n) {
        return IDENTITY_ABSENT;
    }
    assert(n <= cap);
    memcpy(out, data, n);
    *len = n;
    return IDENTITY_OK;
}

int identity_store_replace(unsigned type, const uint8_t *data, size_t len)
{
    assert(type == IDENTITY_TRUST);
    test_writes++;
    if (test_fail) {
        return IDENTITY_ERROR;
    }
    assert(len <= sizeof(test_record));
    memcpy(test_record, data, len);
    test_record_len = len;
    return IDENTITY_OK;
}

const char *nova_net_node(void)
{
    return "node";
}

uint64_t nova_link_accepted_minor(const nova_link *link)
{
    (void)link;
    return test_minor;
}

int nova_link_send(nova_link *link, nova_ws_type type, const uint8_t *data, size_t len)
{
    (void)link;
    assert(type == NOVA_WS_TEXT && len < sizeof(sent));
    memcpy(sent, data, len);
    sent[len] = 0;
    return 0;
}

typedef struct {
    int calls;
    int fail;
    size_t len;
} fake_store;

static int replace(void *ctx, const uint8_t *data, size_t len)
{
    fake_store *store = ctx;
    assert(data && len);
    store->calls++;
    store->len = len;
    return store->fail ? -1 : 0;
}

static char *message(const uint8_t *ca, size_t ca_len, const uint8_t *sig, size_t sig_len)
{
    static const char digits[] = "0123456789abcdef";
    const char prefix[] = "{\"v\":1,\"id\":\"request\",\"node\":\"core\",\"type\":\"trust.update\","
        "\"payload\":{\"next_ca\":\"";
    const char middle[] = "\",\"signature\":\"";
    size_t size = sizeof(prefix) + 2 * ca_len + sizeof(middle) + 2 * sig_len + 4;
    char *text = malloc(size);
    assert(text);
    size_t pos = 0;
    memcpy(text + pos, prefix, sizeof(prefix) - 1);
    pos += sizeof(prefix) - 1;
    for (size_t i = 0; i < ca_len; i++) {
        text[pos++] = digits[ca[i] >> 4];
        text[pos++] = digits[ca[i] & 15];
    }
    memcpy(text + pos, middle, sizeof(middle) - 1);
    pos += sizeof(middle) - 1;
    for (size_t i = 0; i < sig_len; i++) {
        text[pos++] = digits[sig[i] >> 4];
        text[pos++] = digits[sig[i] & 15];
    }
    memcpy(text + pos, "\"}}", 4);
    return text;
}

int main(void)
{
    FILE *f = fopen("build/trust-cases.txt", "r");
    uint8_t *v[24];
    size_t len[24];
    long long now;
    assert(f && fscanf(f, "%lld\n", &now) == 1);
    for (size_t i = 0; i < 24; i++) {
        v[i] = read_hex(f, &len[i]);
    }
    assert(fclose(f) == 0);
    uint8_t *buffer = malloc(NOVA_TRUST_RECORD_MAX);
    uint8_t *prepared = malloc(NOVA_TRUST_RECORD_MAX);
    assert(buffer && prepared);
    size_t used = 0;
    nova_trust_record parsed;
    nova_trust_anchor anchors[3];
    size_t count = 0;
    assert(nova_trust_record_build(buffer, NOVA_TRUST_RECORD_MAX, &used, v[0], len[0],
        v[1], len[1], v[5], len[5]) == 0);
    assert(nova_trust_record_parse(buffer, used, &parsed) == 0);
    assert(parsed.from_len == len[0] && memcmp(parsed.from, v[0], len[0]) == 0);
    assert(parsed.to_len == len[1] && memcmp(parsed.to, v[1], len[1]) == 0);
    assert(parsed.signature_len == len[5] && memcmp(parsed.signature, v[5], len[5]) == 0);
    assert(nova_trust_record_build(buffer, used - 1, &count, v[0], len[0], v[1], len[1],
        v[5], len[5]) != 0);
    for (size_t i = 0; i < used; i++) {
        assert(nova_trust_record_parse(buffer, i, &parsed) != 0);
    }
    assert(nova_trust_anchors(v[0], len[0], buffer, used, now, anchors, &count) == 0);
    assert(count == 2 && anchors[0].len == len[0] && anchors[1].len == len[1]);
    assert(!memcmp(anchors[1].der, v[1], len[1]));
    assert(nova_trust_anchors(v[1], len[1], buffer, used, now, anchors, &count) == 0);
    assert(count == 2 && anchors[1].len == len[0] && !memcmp(anchors[1].der, v[0], len[0]));
    assert(nova_trust_anchors(v[2], len[2], buffer, used, now, anchors, &count) == 0);
    assert(count == 1 && anchors[0].der == v[2]);
    assert(nova_trust_anchors(v[1], len[1], buffer, used, now + 11LL * 366 * 86400,
        anchors, &count) == 0);
    assert(count == 1);
    buffer[used - 1] ^= 1;
    assert(nova_trust_anchors(v[0], len[0], buffer, used, now, anchors, &count) == 0);
    assert(count == 1);
    size_t repaired_len = 0;
    assert(nova_trust_prepare(v[0], len[0], buffer, used, v[1], len[1], v[5], len[5],
        now, prepared, NOVA_TRUST_RECORD_MAX, &repaired_len) == NOVA_TRUST_REPLACE);
    assert(nova_trust_prepare(v[0], len[0], buffer, used, v[1], len[1], v[6], len[6],
        now, prepared, NOVA_TRUST_RECORD_MAX, &repaired_len) == NOVA_TRUST_INVALID);
    buffer[used - 1] ^= 1;
    buffer[0] ^= 1;
    assert(nova_trust_anchors(v[0], len[0], buffer, used, now, anchors, &count) == 0);
    assert(count == 1);
    buffer[0] ^= 1;
    fake_store store = {0};
    nova_env_t env = {0, {0}, "node", NULL};
    char reply[512];
    void *scratch = malloc(NOVA_TRUST_SCRATCH_SIZE);
    assert(scratch);
    char *offer = message(v[1], len[1], v[5], len[5]);
    printf("trust host scratch=%zu record=%zu pending=%zu bytes\n",
        (size_t)NOVA_TRUST_SCRATCH_SIZE, used, strlen(offer));
    bound_record board_bound = {0};
    board_bound.node = (bound_slice){(const uint8_t *)"node", 4};
    board_bound.addresses[0] = (bound_slice){(const uint8_t *)"localhost:1", 11};
    board_bound.count = 1;
    board_bound.ca = (bound_slice){v[0], len[0]};
    board_bound.certificate = (bound_slice){v[4], len[4]};
    test_bound_len = bound_record_encode(test_bound, sizeof(test_bound), &board_bound);
    assert(test_bound_len);
    nova_link *link = (nova_link *)(uintptr_t)1;
    const char nested[] = "{\"type\":\"other\",\"payload\":{\"type\":\"trust.update\"}}";
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)nested, strlen(nested)) == 0);
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 0);
    assert(test_writes == 0 && !sent[0]);
    char *second = message(v[1], len[1], v[6], len[6]);
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)second, strlen(second)) == 1);
    free(second);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 1 && strstr(sent, "\"ok\":true"));
    sent[0] = 0;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 1 && strstr(sent, "\"ok\":true"));
    sent[0] = 0;
    const char *type = strstr(offer, "trust.update");
    assert(type);
    size_t before = (size_t)(type - offer);
    char *escaped = malloc(strlen(offer) + 6);
    assert(escaped);
    memcpy(escaped, offer, before);
    memcpy(escaped + before, "trust\\u002eupdate", 17);
    strcpy(escaped + before + 17, type + strlen("trust.update"));
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)escaped, strlen(escaped)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 1 && strstr(sent, "\"ok\":true"));
    free(escaped);
    sent[0] = 0;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_WAITING, 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 1 && !sent[0]);
    test_minor = 16;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 1 && !sent[0]);
    trust_step(link, NOVA_LINK_WAITING, 1);
    test_minor = 17;
    test_record_len = 0;
    test_fail = 1;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 2 && strstr(sent, "\"reason\":\"storage\""));
    test_fail = 0;
    sent[0] = 0;
    test_load_error = 1;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 2 && strstr(sent, "\"reason\":\"storage\""));
    test_load_error = 2;
    sent[0] = 0;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 2 && strstr(sent, "\"reason\":\"storage\""));
    test_load_error = 0;
    sent[0] = 0;
    test_bound_error = 1;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 2 && strstr(sent, "\"reason\":\"storage\""));
    test_bound_error = 0;
    test_corrupt = 1;
    sent[0] = 0;
    char *bad_offer = message(v[1], len[1], v[6], len[6]);
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)bad_offer, strlen(bad_offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 2 && strstr(sent, "\"reason\":\"invalid\""));
    free(bad_offer);
    sent[0] = 0;
    assert(trust_message(NOVA_WS_TEXT, (const uint8_t *)offer, strlen(offer)) == 1);
    trust_step(link, NOVA_LINK_CONNECTED, 1);
    assert(test_writes == 3 && strstr(sent, "\"ok\":true"));
    test_corrupt = 0;
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], NULL, 0, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, 1) < 0 && store.calls == 0);
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], NULL, 0, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"ok\":true") && store.calls == 1);
    uint8_t digest[WC_SHA384_DIGEST_SIZE];
    char expected[97];
    assert(wc_Sha384Hash(v[1], (word32)len[1], digest) == 0);
    for (size_t i = 0; i < sizeof(digest); i++) {
        snprintf(expected + i * 2, 3, "%02x", digest[i]);
    }
    assert(strstr(reply, expected) && strstr(reply, "\"ref\":\"request\""));
    fail_crypto = 1;
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], NULL, 0, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"reason\":\"storage\"") && store.calls == 1);
    fail_crypto = 0;
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], buffer, used, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"ok\":true") && store.calls == 1);
    store.fail = 1;
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], NULL, 0, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"reason\":\"storage\"") && store.calls == 2);
    store.fail = 0;
    free(offer);
    offer = message(v[21], len[21], v[22], len[22]);
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], buffer, used, 1, now + 86400,
        &env, replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"reason\":\"storage\"") && store.calls == 2);
    free(offer);
    offer = message(v[1], len[1], v[6], len[6]);
    assert(nova_trust_message(offer, strlen(offer), v[0], len[0], NULL, 0, 1, now,
        &env, replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) > 0);
    assert(strstr(reply, "\"reason\":\"invalid\"") && store.calls == 2);
    assert(nova_trust_message("{", 1, v[0], len[0], NULL, 0, 1, now, &env,
        replace, &store, scratch, NOVA_TRUST_SCRATCH_SIZE, reply, sizeof(reply)) < 0 &&
        store.calls == 2);
    free(offer);
    free(scratch);
    size_t prepared_len = 0;
    assert(nova_trust_prepare(v[0], len[0], buffer, used, v[1], len[1], v[5], len[5],
        now, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) == NOVA_TRUST_SAME);
    assert(nova_trust_prepare(v[0], len[0], buffer, used, v[21], len[21], v[22], len[22],
        now + 86400, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) == NOVA_TRUST_DEFER);
    assert(nova_trust_prepare(v[1], len[1], buffer, used, v[21], len[21], v[22], len[22],
        now + 86400, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) == NOVA_TRUST_DEFER);
    assert(nova_trust_prepare(v[1], len[1], buffer, used, v[21], len[21], v[22], len[22],
        now + 3650LL * 86400 - 43200, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) ==
        NOVA_TRUST_REPLACE);
    assert(nova_trust_record_parse(prepared, prepared_len, &parsed) == 0);
    assert(parsed.from_len == len[1] && !memcmp(parsed.from, v[1], len[1]));
    v[22][0] ^= 1;
    assert(nova_trust_prepare(v[1], len[1], buffer, used, v[21], len[21], v[22], len[22],
        now + 86400, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) == NOVA_TRUST_INVALID);
    v[22][0] ^= 1;
    buffer[16 + len[0]] ^= 1;
    assert(nova_trust_prepare(v[0], len[0], buffer, used, v[21], len[21], v[23], len[23],
        now + 86400, prepared, NOVA_TRUST_RECORD_MAX, &prepared_len) == NOVA_TRUST_REPLACE);
    buffer[16 + len[0]] ^= 1;
    /* A single B -> C record cannot retain B while the bound CA remains A. */
    assert(nova_trust_offer_check(v[1], len[1], v[21], len[21], v[22], len[22],
        now + 86400) == 0);
    assert(nova_trust_record_build(buffer, NOVA_TRUST_RECORD_MAX, &used, v[1], len[1],
        v[21], len[21], v[22], len[22]) == 0);
    assert(nova_trust_anchors(v[0], len[0], buffer, used, now, anchors, &count) == 0);
    assert(count == 1);
    for (size_t i = 0; i < 24; i++) {
        free(v[i]);
    }
    free(buffer);
    free(prepared);
    puts("trust store tests passed");
    return 0;
}
