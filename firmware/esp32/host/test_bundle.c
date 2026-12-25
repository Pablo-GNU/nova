#include "nova/bundle.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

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

int main(void)
{
    const uint8_t bytes[] = "{}";
    const uint8_t sig[] = {0};
    const char fingerprint[97] = {0};
    nova_bundle out;

    memset(&out, 0, sizeof(out));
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
    puts("bundle argument tests passed");
    return 0;
}
