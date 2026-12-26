#include "nova/renewal_reply.h"
#include "cert_internal.h"
#include "json_internal.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

int nova_renewal_nonce(WC_RNG *rng, char *out, size_t cap)
{
    static const char hex[] = "0123456789abcdef";
    uint8_t bytes[32];
    if (out && cap) {
        out[0] = '\0';
    }
    if (!rng || !out || cap < NOVA_RENEWAL_NONCE_CAP ||
        wc_RNG_GenerateBlock(rng, bytes, sizeof(bytes)) != 0) {
        return -1;
    }
    for (size_t i = 0; i < sizeof(bytes); i++) {
        out[2 * i] = hex[bytes[i] >> 4];
        out[2 * i + 1] = hex[bytes[i] & 15];
    }
    out[64] = '\0';
    return 0;
}

int nova_renewal_request(WC_RNG *rng, const nova_env_t *e, const uint8_t *key_der,
    size_t key_len, const char *nonce, char *out, size_t cap)
{
    uint8_t *csr;
    size_t len = 0;
    int ret = -1;
    if (!rng || !e || !key_der || !key_len || !nonce || !out) {
        return -1;
    }
    csr = XMALLOC(NOVA_RENEWAL_CSR_CAP, NULL, TEMP);
    if (!csr) {
        return -1;
    }
    if (nova_identity_csr(rng, key_der, key_len, csr, NOVA_RENEWAL_CSR_CAP, &len) == 0) {
        ret = nova_build_cert_renew(out, cap, e, csr, len, nonce);
    }
    XFREE(csr, NULL, TEMP);
    return ret;
}

void nova_renewal_result_free(nova_renewal_result *result)
{
    if (!result) {
        return;
    }
    nova_bundle_free(&result->bundle);
    XFREE(result->signed_bytes, NULL, TEMP);
    XFREE(result->signature, NULL, TEMP);
    memset(result, 0, sizeof(*result));
}

static void whitespace(const char **p)
{
    while (**p == ' ' || **p == '\n' || **p == '\r' || **p == '\t') {
        (*p)++;
    }
}

static int token(const char **p, char c)
{
    whitespace(p);
    if (**p != c) {
        return -1;
    }
    (*p)++;
    return 0;
}

/* SignedBundle is a JSON object containing two arrays of u8, not hex or base64. */
static int byte_array(const char **p, uint8_t *out, size_t cap, size_t *len)
{
    size_t n = 0;
    if (token(p, '[')) {
        return -1;
    }
    whitespace(p);
    if (**p == ']') {
        (*p)++;
        *len = 0;
        return 0;
    }
    for (;;) {
        unsigned value = 0;
        unsigned digits = 0;
        whitespace(p);
        if (**p < '0' || **p > '9') {
            return -1;
        }
        if (**p == '0' && (*p)[1] >= '0' && (*p)[1] <= '9') {
            return -1;
        }
        while (**p >= '0' && **p <= '9') {
            value = value * 10 + (unsigned)(*(*p)++ - '0');
            if (++digits > 3 || value > 255) {
                return -1;
            }
        }
        if (n >= cap) {
            return -1;
        }
        if (out) {
            out[n] = (uint8_t)value;
        }
        n++;
        whitespace(p);
        if (**p == ']') {
            (*p)++;
            *len = n;
            return 0;
        }
        if (*(*p)++ != ',') {
            return -1;
        }
    }
}

static int signed_bundle(const char *text, nova_renewal_result *result)
{
    const char *p = text;
    const char *array;
    size_t len;
    unsigned seen = 0;
    if (token(&p, '{')) {
        return -1;
    }
    for (;;) {
        unsigned field;
        whitespace(&p);
        if (strncmp(p, "\"bundle\"", 8) == 0) {
            field = 1;
            p += 8;
        } else if (strncmp(p, "\"sig\"", 5) == 0) {
            field = 2;
            p += 5;
        } else {
            return -1;
        }
        if ((seen & field) || token(&p, ':')) {
            return -1;
        }
        seen |= field;
        array = p;
        if (byte_array(&p, NULL, NOVA_BUNDLE_MAX_SIZE, &len) || len == 0) {
            return -1;
        }
        uint8_t *bytes = XMALLOC(len, NULL, TEMP);
        if (!bytes) {
            return -1;
        }
        if (field == 1) {
            result->signed_bytes = bytes;
            result->signed_len = len;
        } else {
            result->signature = bytes;
            result->signature_len = len;
        }
        if (byte_array(&array, bytes, len, &len)) {
            return -1;
        }
        whitespace(&p);
        if (*p == '}') {
            p++;
            break;
        }
        if (*p++ != ',') {
            return -1;
        }
    }
    whitespace(&p);
    return seen == 3 && *p == '\0' ? 0 : -1;
}

static int unique_fields(const cJSON *object)
{
    const cJSON *a;
    const cJSON *b;
    if (!cJSON_IsObject(object) || (object->type & NOVA_EMBEDDED_NUL)) {
        return 0;
    }
    cJSON_ArrayForEach(a, object) {
        for (b = a->next; b; b = b->next) {
            if (strcmp(a->string, b->string) == 0) {
                return 0;
            }
        }
    }
    return 1;
}

static int string_value(const cJSON *item)
{
    return cJSON_IsString(item) && item->valuestring && !(item->type & NOVA_EMBEDDED_NUL);
}

static int expiry(const nova_bundle *bundle, int64_t *out)
{
    DecodedCert *cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    int ret = -1;
    if (!cert) {
        return -1;
    }
    if (nova_cert_parse(cert, bundle->client_cert, bundle->client_cert_len) == 0) {
        ret = nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, out);
    }
    wc_FreeDecodedCert(cert);
    XFREE(cert, NULL, TEMP);
    return ret;
}

int nova_renewal_parse(const char *json, size_t len, const char *request_id,
    const nova_renewal_pin *pin, const char *nonce, int64_t now, nova_renewal_result *out)
{
    cJSON *root = NULL;
    const cJSON *type;
    const cJSON *ref;
    const cJSON *payload;
    const cJSON *bundle;
    const cJSON *reason;
    nova_renewal_result result = {0};
    int ret = NOVA_BUNDLE_MALFORMED;
    if (out) {
        memset(out, 0, sizeof(*out));
    }
    if (!out || !json || !len || len > NOVA_RENEWAL_REPLY_MAX || !request_id ||
        !pin || pin->anchor_count > NOVA_RENEWAL_MAX_ANCHORS ||
        (pin->anchor_count && !pin->anchors) ||
        (!pin->anchor_count && (!pin->ca_cert || !pin->ca_cert_len)) || !pin->node_id ||
        !pin->fingerprint || !nonce) {
        return ret;
    }
    root = nova_json_parse_object(json, len);
    if (!root) {
        goto done;
    }
    type = cJSON_GetObjectItemCaseSensitive(root, "type");
    ref = cJSON_GetObjectItemCaseSensitive(root, "ref");
    if (!string_value(type)) {
        goto done;
    }
    if (strcmp(type->valuestring, "cert.renew.result") != 0 || !string_value(ref) ||
        strcmp(ref->valuestring, request_id) != 0) {
        ret = NOVA_RENEWAL_IGNORED;
        goto done;
    }
    payload = cJSON_GetObjectItemCaseSensitive(root, "payload");
    if (!unique_fields(payload)) {
        goto done;
    }
    bundle = cJSON_GetObjectItemCaseSensitive(payload, "bundle");
    reason = cJSON_GetObjectItemCaseSensitive(payload, "reason");
    if (cJSON_IsNull(bundle)) {
        bundle = NULL;
    }
    if (cJSON_IsNull(reason)) {
        reason = NULL;
    }
    if (!!bundle == !!reason) {
        goto done;
    }
    if (reason) {
        if (!string_value(reason)) {
            goto done;
        }
        ret = strcmp(reason->valuestring, "unavailable") == 0 ?
            NOVA_RENEWAL_REFUSED_UNAVAILABLE : NOVA_RENEWAL_REFUSED;
        goto done;
    }
    if (!string_value(bundle) || signed_bundle(bundle->valuestring, &result)) {
        goto done;
    }
    cJSON_Delete(root);
    root = NULL;
    ret = nova_bundle_verify(result.signed_bytes, result.signed_len, result.signature,
        result.signature_len, nonce, pin->fingerprint, now, &result.bundle);
    if (ret) {
        goto done;
    }
    ret = NOVA_BUNDLE_MALFORMED;
    if (expiry(&result.bundle, &result.not_after)) {
        goto done;
    }
    ret = NOVA_RENEWAL_PIN_MISMATCH;
    if (pin->anchor_count) {
        for (result.anchor_index = 0; result.anchor_index < pin->anchor_count;
            result.anchor_index++) {
            const nova_renewal_anchor *anchor = &pin->anchors[result.anchor_index];
            if (anchor->der && anchor->len == result.bundle.ca_cert_len &&
                memcmp(anchor->der, result.bundle.ca_cert, anchor->len) == 0) {
                break;
            }
        }
        if (result.anchor_index == pin->anchor_count) {
            goto done;
        }
    } else if (result.bundle.ca_cert_len != pin->ca_cert_len ||
        memcmp(result.bundle.ca_cert, pin->ca_cert, pin->ca_cert_len) != 0) {
        goto done;
    }
    if (strcmp(result.bundle.node_id, pin->node_id) != 0 || result.not_after <= pin->not_after) {
        goto done;
    }
    *out = result;
    memset(&result, 0, sizeof(result));
    ret = NOVA_RENEWAL_OK;
done:
    cJSON_Delete(root);
    nova_renewal_result_free(&result);
    return ret;
}
