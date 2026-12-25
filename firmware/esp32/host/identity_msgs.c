#include <wolfssl/options.h>
#include <wolfssl/ssl.h>
#include "nova/identity.h"

#include <stdio.h>

int main(void)
{
    WC_RNG rng;
    unsigned char key[NOVA_IDENTITY_KEY_DER_MAX];
    unsigned char csr[NOVA_IDENTITY_CSR_DER_MAX];
    char fingerprint[NOVA_FINGERPRINT_SIZE];
    size_t key_len = 0;
    size_t csr_len = 0;
    int ret = 1;

    if (wolfSSL_Init() != WOLFSSL_SUCCESS) {
        return 1;
    }
    if (wc_InitRng(&rng) != 0) {
        wolfSSL_Cleanup();
        return 1;
    }
    if (nova_identity_generate(&rng, key, sizeof(key), &key_len) != 0 ||
        nova_identity_fingerprint(key, key_len, fingerprint) != 0 ||
        nova_identity_csr(&rng, key, key_len, csr, sizeof(csr), &csr_len) != 0) {
        goto done;
    }
    if (printf("%s\n", fingerprint) < 0) {
        goto done;
    }
    for (size_t i = 0; i < csr_len; i++) {
        if (printf("%02x", csr[i]) < 0) {
            goto done;
        }
    }
    if (putchar('\n') == EOF || fflush(stdout) == EOF) {
        goto done;
    }
    ret = 0;
done:
    for (size_t i = 0; i < sizeof(key); i++) {
        ((volatile unsigned char *)key)[i] = 0;
    }
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    return ret;
}
