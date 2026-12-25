#define _POSIX_C_SOURCE 200809L
#include "nova/pairing.h"
#include "cJSON.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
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
        if (!live) {
            abort();
        }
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

static int match_hex_line(const uint8_t *bytes, size_t len)
{
    static const char digits[] = "0123456789abcdef";
    for (size_t i = 0; i < len; i++) {
        if (getchar() != digits[bytes[i] >> 4] || getchar() != digits[bytes[i] & 15]) {
            return 0;
        }
    }
    return getchar() == '\n';
}

static int flush_output(nova_pairing *p)
{
    const uint8_t *data;
    size_t len;
    data = nova_pairing_output(p, &len);
    if (len && fwrite(data, 1, len, stdout) != len) {
        return -1;
    }
    nova_pairing_sent(p, len);
    return fflush(stdout);
}

int main(int argc, char **argv)
{
    WC_RNG rng;
    nova_pairing_config cfg;
    nova_pairing *p = NULL;
    uint8_t *key = NULL;
    size_t key_len;
    int status = 1;
    int c;
    int expired = argc > 1 && strcmp(argv[1], "expired") == 0;
    int storage = argc > 1 && strcmp(argv[1], "storage") == 0;
    int after_commit = argc > 1 && strcmp(argv[1], "after_commit") == 0;
    int allocation = argc > 2 && strcmp(argv[1], "allocation") == 0;
    cJSON_Hooks hooks = {tracked_malloc, tracked_free};
    if (wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) != 0 ||
        wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&rng) != 0) {
        return 1;
    }
    cJSON_InitHooks(&hooks);
    if (argc > 1 && strcmp(argv[1], "already_bound") == 0) {
        p = nova_pairing_new_bound("core", "cert");
    } else {
        key = malloc(NOVA_IDENTITY_KEY_DER_MAX);
        if (!key || nova_identity_generate(&rng, key, NOVA_IDENTITY_KEY_DER_MAX, &key_len)) {
            goto done;
        }
        cfg = (nova_pairing_config){"esp-test", "linux", "test", key, key_len, &rng};
        if (allocation) {
            allocs = 0;
            fail_at = (size_t)strtoull(argv[2], NULL, 10);
            if (!fail_at) {
                goto done;
            }
        }
        p = nova_pairing_new(&cfg);
    }
    if (!p) {
        status = allocation && did_fail ? 2 : 1;
        goto done;
    }
    if (flush_output(p)) {
        goto done;
    }
    if (nova_pairing_state(p) == NOVA_PAIR_BOUND) {
        status = 0;
        goto done;
    }
    while ((c = getchar()) != EOF) {
        uint8_t byte = (uint8_t)c;
        int ret = nova_pairing_receive(p, &byte, 1, expired ? INT64_MAX : (int64_t)time(NULL));
        if (nova_pairing_state(p) == NOVA_PAIR_COMMIT) {
            const nova_bundle *result = nova_pairing_result(p);
            if (!result || strcmp(result->node_id, "esp-test") ||
                result->core_addrs_count != 1 ||
                strcmp(result->core_addrs[0], "localhost:1234") || !result->client_cert_len ||
                !result->ca_cert_len) {
                goto done;
            }
            size_t pending;
            if (allocation && (!match_hex_line(result->ca_cert, result->ca_cert_len) ||
                    !match_hex_line(result->client_cert, result->client_cert_len))) {
                goto done;
            }
            (void)nova_pairing_output(p, &pending);
            if (pending != 0) {
                goto done;
            }
            if (after_commit) {
                static const uint8_t extra = 'x';
                if (nova_pairing_receive(p, &extra, 1, 0) >= 0 ||
                    nova_pairing_state(p) != NOVA_PAIR_FAILED || nova_pairing_result(p)) {
                    goto done;
                }
                (void)nova_pairing_output(p, &pending);
                if (pending != 0) {
                    goto done;
                }
                status = 0;
                goto done;
            }
            nova_pairing_committed(p, !storage);
        }
        if (flush_output(p)) {
            goto done;
        }
        if (ret || nova_pairing_state(p) == NOVA_PAIR_FAILED ||
            nova_pairing_state(p) == NOVA_PAIR_BOUND) {
            if (allocation && nova_pairing_state(p) == NOVA_PAIR_FAILED) {
                status = did_fail ? 2 : 1;
            } else {
                status = 0;
            }
            break;
        }
    }
done:
    fail_at = 0;
    nova_pairing_free(p);
    if (key) {
        volatile uint8_t *wipe = key;
        for (size_t i = 0; i < NOVA_IDENTITY_KEY_DER_MAX; i++) {
            wipe[i] = 0;
        }
        free(key);
    }
    cJSON_InitHooks(NULL);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    if (live != 0) {
        return 1;
    }
    if (allocation && did_fail && status == 0) {
        return 2;
    }
    return status;
}
