#include "nova/pairing.h"
#include "json_internal.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

struct nova_pairing {
    nova_pair_state state;
    WC_RNG *rng;
    uint8_t *key;
    size_t key_len;
    char nonce[65];
    char fingerprint[97];
    uint8_t *input;
    size_t input_len;
    size_t input_cap;
    uint8_t *output;
    size_t output_len;
    size_t output_offset;
    unsigned messages;
    nova_bundle result;
};

static void wipe(void *ptr, size_t len)
{
    volatile uint8_t *p = ptr;
    while (len--) {
        *p++ = 0;
    }
}

static void hex_encode(const uint8_t *in, size_t len, char *out)
{
    static const char digits[] = "0123456789abcdef";
    for (size_t i = 0; i < len; i++) {
        out[2 * i] = digits[in[i] >> 4];
        out[2 * i + 1] = digits[in[i] & 15];
    }
    out[len * 2] = '\0';
}

static int digit(char c)
{
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

static uint8_t *hex_decode(const char *text, size_t *len)
{
    size_t n = strlen(text);
    uint8_t *out;
    if (n % 2) {
        return NULL;
    }
    out = XMALLOC(n / 2 + 1, NULL, TEMP);
    if (!out) {
        return NULL;
    }
    for (size_t i = 0; i < n; i += 2) {
        int a = digit(text[i]);
        int b = digit(text[i + 1]);
        if (a < 0 || b < 0) {
            XFREE(out, NULL, TEMP);
            return NULL;
        }
        out[i / 2] = (uint8_t)(a * 16 + b);
    }
    *len = n / 2;
    return out;
}

static int queue(nova_pairing *p, const char *json)
{
    size_t remaining = p->output_len - p->output_offset;
    size_t n = strlen(json);
    uint8_t *buffer;
    if (n >= NOVA_PAIR_LINE_MAX || remaining > NOVA_PAIR_LINE_MAX - n - 1) {
        return -1;
    }
    buffer = XMALLOC(remaining + n + 1, NULL, TEMP);
    if (!buffer) {
        return -1;
    }
    if (remaining) {
        memcpy(buffer, p->output + p->output_offset, remaining);
    }
    memcpy(buffer + remaining, json, n);
    buffer[remaining + n] = '\n';
    XFREE(p->output, NULL, TEMP);
    p->output = buffer;
    p->output_offset = 0;
    p->output_len = remaining + n + 1;
    return 0;
}

static int queue_json(nova_pairing *p, cJSON *object)
{
    char *text;
    cJSON *validated;
    int ret = -1;
    if (!object) {
        return -1;
    }
    text = cJSON_PrintUnformatted(object);
    if (text) {
        validated = nova_json_parse_object(text, strlen(text));
        if (validated) {
            ret = queue(p, text);
            cJSON_Delete(validated);
        }
        cJSON_free(text);
    }
    cJSON_Delete(object);
    return ret;
}

static cJSON *message(const char *type)
{
    cJSON *root = cJSON_CreateObject();
    if (root && !cJSON_AddStringToObject(root, "t", type)) {
        cJSON_Delete(root);
        return NULL;
    }
    return root;
}

static int add(cJSON *object, const char *key, const char *value)
{
    return cJSON_AddStringToObject(object, key, value) ? 0 : -1;
}

nova_pairing *nova_pairing_new(const nova_pairing_config *cfg)
{
    nova_pairing *p;
    cJSON *hello;
    uint8_t nonce[32];
    if (!cfg || !cfg->name || !cfg->os || !cfg->user || !cfg->key_der || !cfg->rng ||
        !cfg->key_der_len || cfg->key_der_len > NOVA_IDENTITY_KEY_DER_MAX ||
        strlen(cfg->name) > 64 || strlen(cfg->os) > 64 || strlen(cfg->user) > 64) {
        return NULL;
    }
    p = XMALLOC(sizeof(*p), NULL, TEMP);
    if (!p) {
        return NULL;
    }
    memset(p, 0, sizeof(*p));
    p->key = XMALLOC(cfg->key_der_len, NULL, TEMP);
    if (!p->key) {
        nova_pairing_free(p);
        return NULL;
    }
    memcpy(p->key, cfg->key_der, cfg->key_der_len);
    p->key_len = cfg->key_der_len;
    p->rng = cfg->rng;
    if (wc_RNG_GenerateBlock(p->rng, nonce, sizeof(nonce)) != 0 ||
        nova_identity_fingerprint(p->key, p->key_len, p->fingerprint) != 0) {
        nova_pairing_free(p);
        return NULL;
    }
    hex_encode(nonce, sizeof(nonce), p->nonce);
    wipe(nonce, sizeof(nonce));
    hello = message("hello");
    if (!hello || add(hello, "name", cfg->name) || add(hello, "os", cfg->os) ||
        add(hello, "user", cfg->user) || add(hello, "app", "control") ||
        add(hello, "fingerprint", p->fingerprint) || add(hello, "nonce", p->nonce)) {
        cJSON_Delete(hello);
        nova_pairing_free(p);
        return NULL;
    }
    if (queue_json(p, hello)) {
        nova_pairing_free(p);
        return NULL;
    }
    p->state = NOVA_PAIR_WAIT_CSR_REQUEST;
    return p;
}

nova_pairing *nova_pairing_new_bound(const char *core, const char *cert)
{
    nova_pairing *p;
    cJSON *object;
    if (!core || !cert) {
        return NULL;
    }
    p = XMALLOC(sizeof(*p), NULL, TEMP);
    if (!p) {
        return NULL;
    }
    memset(p, 0, sizeof(*p));
    object = message("already_bound");
    if (!object || add(object, "core", core) || add(object, "cert_fingerprint", cert)) {
        cJSON_Delete(object);
        nova_pairing_free(p);
        return NULL;
    }
    if (queue_json(p, object)) {
        nova_pairing_free(p);
        return NULL;
    }
    p->state = NOVA_PAIR_BOUND;
    return p;
}

static int send_csr(nova_pairing *p)
{
    uint8_t *csr = XMALLOC(NOVA_IDENTITY_CSR_DER_MAX, NULL, TEMP);
    char *hex = XMALLOC(2 * NOVA_IDENTITY_CSR_DER_MAX + 1, NULL, TEMP);
    size_t len = 0;
    cJSON *object = NULL;
    int ret = -1;
    if (!csr || !hex || nova_identity_csr(p->rng, p->key, p->key_len, csr,
            NOVA_IDENTITY_CSR_DER_MAX, &len) != 0) {
        goto done;
    }
    hex_encode(csr, len, hex);
    object = message("csr");
    if (!object || add(object, "csr", hex)) {
        cJSON_Delete(object);
        goto done;
    }
    ret = queue_json(p, object);
done:
    XFREE(csr, NULL, TEMP);
    XFREE(hex, NULL, TEMP);
    return ret;
}

static const char *reason(int code)
{
    switch (code) {
        case NOVA_BUNDLE_SIGNATURE:
            return "pairing bundle rejected: signature does not verify";
        case NOVA_BUNDLE_NONCE:
            return "pairing bundle rejected: nonce mismatch";
        case NOVA_BUNDLE_ADDRESS:
            return "pairing bundle rejected: no core address";
        case NOVA_BUNDLE_CHAIN:
            return "pairing bundle rejected: client certificate: certificate not trusted";
        case NOVA_BUNDLE_EXPIRED:
            return "pairing bundle rejected: client certificate: certificate expired";
        case NOVA_BUNDLE_NOT_YET_VALID:
            return "pairing bundle rejected: client certificate: certificate not yet valid";
        case NOVA_BUNDLE_IDENTITY:
            return "pairing bundle rejected: identity or role does not match this client";
        case NOVA_BUNDLE_KEY:
            return "pairing bundle rejected: certificate is for another key";
        default:
            return "pairing bundle rejected: malformed";
    }
}

static void reject(nova_pairing *p, const char *why)
{
    cJSON *object = message("rejected");
    if (object && !add(object, "reason", why)) {
        (void)queue_json(p, object);
    } else {
        cJSON_Delete(object);
    }
    p->state = NOVA_PAIR_FAILED;
}

static int receive_bundle(nova_pairing *p, const cJSON *root, int64_t now)
{
    const cJSON *b = cJSON_GetObjectItemCaseSensitive(root, "bundle");
    const cJSON *s = cJSON_GetObjectItemCaseSensitive(root, "sig");
    uint8_t *bundle = NULL;
    uint8_t *sig = NULL;
    size_t bundle_len = 0;
    size_t sig_len = 0;
    int code = NOVA_BUNDLE_MALFORMED;
    if (cJSON_IsString(b) && cJSON_IsString(s) &&
        !(b->type & NOVA_EMBEDDED_NUL) && !(s->type & NOVA_EMBEDDED_NUL)) {
        bundle = hex_decode(b->valuestring, &bundle_len);
        sig = hex_decode(s->valuestring, &sig_len);
        if (bundle && sig) {
            code = nova_bundle_verify(bundle, bundle_len, sig, sig_len, p->nonce,
                p->fingerprint, now, &p->result);
        }
    }
    XFREE(bundle, NULL, TEMP);
    XFREE(sig, NULL, TEMP);
    if (code) {
        reject(p, reason(code));
        return -1;
    }
    p->state = NOVA_PAIR_COMMIT;
    return 0;
}

static int process(nova_pairing *p, int64_t now)
{
    cJSON *root = nova_json_parse_object_depth((const char *)p->input, p->input_len, 128);
    const cJSON *type;
    int ret = -1;
    if (!root || ++p->messages > 4) {
        goto done;
    }
    type = cJSON_GetObjectItemCaseSensitive(root, "t");
    if (!cJSON_IsString(type) || (type->type & NOVA_EMBEDDED_NUL)) {
        goto done;
    }
    if (strcmp(type->valuestring, "csr_request") == 0) {
        if (send_csr(p) == 0) {
            p->state = NOVA_PAIR_WAIT_BUNDLE;
            ret = 0;
        }
    } else if (p->state == NOVA_PAIR_WAIT_BUNDLE && strcmp(type->valuestring, "bundle") == 0) {
        ret = receive_bundle(p, root, now);
    }
done:
    cJSON_Delete(root);
    if (ret && p->state != NOVA_PAIR_FAILED) {
        p->state = NOVA_PAIR_FAILED;
    }
    return ret;
}

int nova_pairing_receive(nova_pairing *p, const uint8_t *data, size_t len, int64_t now)
{
    if (!p || (!data && len)) {
        return -1;
    }
    if (p->state >= NOVA_PAIR_COMMIT) {
        p->state = NOVA_PAIR_FAILED;
        return -1;
    }
    for (size_t i = 0; i < len; i++) {
        if (data[i] == '\n') {
            if (process(p, now)) {
                return -1;
            }
            p->input_len = 0;
            if (p->state == NOVA_PAIR_COMMIT && i + 1 < len) {
                p->state = NOVA_PAIR_FAILED;
                return -1;
            }
        } else {
            if (p->input_len >= NOVA_PAIR_LINE_MAX - 1) {
                p->state = NOVA_PAIR_FAILED;
                return -1;
            }
            if (p->input_len == p->input_cap) {
                size_t cap = p->input_cap ? p->input_cap * 2 : 256;
                uint8_t *next;
                if (cap > NOVA_PAIR_LINE_MAX) {
                    cap = NOVA_PAIR_LINE_MAX;
                }
                next = XMALLOC(cap, NULL, TEMP);
                if (!next) {
                    p->state = NOVA_PAIR_FAILED;
                    return -1;
                }
                if (p->input_len) {
                    memcpy(next, p->input, p->input_len);
                }
                if (p->input) {
                    wipe(p->input, p->input_cap);
                    XFREE(p->input, NULL, TEMP);
                }
                p->input = next;
                p->input_cap = cap;
            }
            p->input[p->input_len++] = data[i];
        }
    }
    return 0;
}

const uint8_t *nova_pairing_output(const nova_pairing *p, size_t *len)
{
    if (!len) {
        return NULL;
    }
    *len = p ? p->output_len - p->output_offset : 0;
    return *len ? p->output + p->output_offset : NULL;
}

void nova_pairing_sent(nova_pairing *p, size_t len)
{
    if (p && len <= p->output_len - p->output_offset) {
        p->output_offset += len;
    }
}

nova_pair_state nova_pairing_state(const nova_pairing *p)
{
    return p ? p->state : NOVA_PAIR_FAILED;
}

const nova_bundle *nova_pairing_result(const nova_pairing *p)
{
    return p && (p->state == NOVA_PAIR_COMMIT || p->state == NOVA_PAIR_BOUND) &&
        p->result.node_id ? &p->result : NULL;
}

void nova_pairing_committed(nova_pairing *p, int ok)
{
    if (!p || p->state != NOVA_PAIR_COMMIT) {
        return;
    }
    if (!ok) {
        reject(p, "storage");
    } else if (queue(p, "{\"t\":\"bound\"}")) {
        p->state = NOVA_PAIR_FAILED;
    } else {
        p->state = NOVA_PAIR_BOUND;
    }
}

void nova_pairing_free(nova_pairing *p)
{
    if (!p) {
        return;
    }
    nova_bundle_free(&p->result);
    if (p->key) {
        wipe(p->key, p->key_len);
        XFREE(p->key, NULL, TEMP);
    }
    if (p->input) {
        wipe(p->input, p->input_cap);
        XFREE(p->input, NULL, TEMP);
    }
    XFREE(p->output, NULL, TEMP);
    wipe(p, sizeof(*p));
    XFREE(p, NULL, TEMP);
}
