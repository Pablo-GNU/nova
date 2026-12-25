#include "nova/pairing.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <wolfssl/ssl.h>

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
    if (wolfSSL_Init() != WOLFSSL_SUCCESS || wc_InitRng(&rng) != 0) {
        return 1;
    }
    if (argc > 1 && strcmp(argv[1], "already_bound") == 0) {
        p = nova_pairing_new_bound("core", "cert");
    } else {
        key = malloc(NOVA_IDENTITY_KEY_DER_MAX);
        if (!key || nova_identity_generate(&rng, key, NOVA_IDENTITY_KEY_DER_MAX, &key_len)) {
            goto done;
        }
        cfg = (nova_pairing_config){"esp-test", "linux", "test", key, key_len, &rng};
        p = nova_pairing_new(&cfg);
    }
    if (!p || flush_output(p)) {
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
            status = 0;
            break;
        }
    }
done:
    nova_pairing_free(p);
    if (key) {
        volatile uint8_t *wipe = key;
        for (size_t i = 0; i < NOVA_IDENTITY_KEY_DER_MAX; i++) {
            wipe[i] = 0;
        }
        free(key);
    }
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    return status;
}
