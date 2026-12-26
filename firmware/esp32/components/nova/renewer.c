#include "nova/renewer.h"
#include "nova/renewal.h"
#include "cert_internal.h"
#include "json_internal.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

struct nova_renewer {
    nova_renewer_config cfg;
    nova_bundle snapshot;
    nova_bundle aside;
    int snapshot_slot;
    int64_t snapshot_expiry;
    int has_snapshot;
    int has_aside;
    int jitter_set;
    uint32_t jitter;
    int retry_set;
    nova_renewal_timer retry;
    int forced;
    int prepared;
    int flight;
    nova_renewal_timer deadline;
    char nonce[NOVA_RENEWAL_NONCE_CAP];
    char id[27];
};

static char *copy_string(const char *s)
{
    size_t n = strlen(s) + 1;
    char *p = XMALLOC(n, NULL, TEMP);
    if (p) {
        memcpy(p, s, n);
    }
    return p;
}

static int valid_address(const char *s)
{
    const char *colon = strrchr(s, ':');
    unsigned port = 0;
    if (!colon || colon == s || !colon[1] || strlen(s) > NOVA_BUNDLE_MAX_ADDR_LEN) {
        return 0;
    }
    for (const char *p = colon + 1; *p; p++) {
        if (*p < '0' || *p > '9' || port > 6553 || (port == 6553 && *p > '5')) {
            return 0;
        }
        port = port * 10 + (unsigned)(*p - '0');
    }
    return port != 0;
}

static int copy_bundle(nova_bundle *dst, const nova_bundle *src)
{
    memset(dst, 0, sizeof(*dst));
    if (!src || !src->node_id || !src->core_addrs || !src->core_addrs_count ||
        src->core_addrs_count > NOVA_BUNDLE_MAX_ADDRS || !src->ca_cert || !src->ca_cert_len ||
        src->ca_cert_len > NOVA_BUNDLE_MAX_SIZE || !src->client_cert || !src->client_cert_len ||
        src->client_cert_len > NOVA_BUNDLE_MAX_SIZE || strlen(src->node_id) > 128) {
        return -2;
    }
    for (size_t i = 0; i < src->core_addrs_count; i++) {
        if (!src->core_addrs[i] || !valid_address(src->core_addrs[i])) {
            return -2;
        }
    }
    dst->node_id = copy_string(src->node_id);
    dst->core_addrs = XMALLOC(src->core_addrs_count * sizeof(char *), NULL, TEMP);
    if (!dst->node_id || !dst->core_addrs) {
        goto fail;
    }
    memset(dst->core_addrs, 0, src->core_addrs_count * sizeof(char *));
    dst->core_addrs_count = src->core_addrs_count;
    for (size_t i = 0; i < src->core_addrs_count; i++) {
        dst->core_addrs[i] = copy_string(src->core_addrs[i]);
        if (!dst->core_addrs[i]) {
            goto fail;
        }
    }
    dst->ca_cert = XMALLOC(src->ca_cert_len, NULL, TEMP);
    dst->client_cert = XMALLOC(src->client_cert_len, NULL, TEMP);
    if (!dst->ca_cert || !dst->client_cert) {
        goto fail;
    }
    dst->ca_cert_len = src->ca_cert_len;
    dst->client_cert_len = src->client_cert_len;
    memcpy(dst->ca_cert, src->ca_cert, src->ca_cert_len);
    memcpy(dst->client_cert, src->client_cert, src->client_cert_len);
    return 0;
fail:
    nova_bundle_free(dst);
    return -1;
}

static int equal_bundle(const nova_bundle *a, const nova_bundle *b)
{
    if (strcmp(a->node_id, b->node_id) || a->core_addrs_count != b->core_addrs_count ||
        a->ca_cert_len != b->ca_cert_len || a->client_cert_len != b->client_cert_len ||
        memcmp(a->ca_cert, b->ca_cert, a->ca_cert_len) ||
        memcmp(a->client_cert, b->client_cert, a->client_cert_len)) {
        return 0;
    }
    for (size_t i = 0; i < a->core_addrs_count; i++) {
        if (strcmp(a->core_addrs[i], b->core_addrs[i])) {
            return 0;
        }
    }
    return 1;
}

static int dates(const nova_bundle *b, int64_t *before, int64_t *after)
{
    DecodedCert *cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    int ret = -1;
    if (!cert) {
        return -1;
    }
    if (nova_cert_parse(cert, b->client_cert, b->client_cert_len) == 0 &&
        !nova_cert_date_seconds(cert->beforeDate, cert->beforeDateLen, before) &&
        !nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, after)) {
        ret = 0;
    }
    wc_FreeDecodedCert(cert);
    XFREE(cert, NULL, TEMP);
    return ret;
}

static int validate(nova_renewer *r, const nova_bundle *b, int64_t now, int current,
    int64_t *after)
{
    int64_t before;
    if (dates(b, &before, after) || *after < before) {
        return -1;
    }
    return nova_check_client_certificate(b->client_cert, b->client_cert_len, b->ca_cert,
        b->ca_cert_len, b->node_id, "control", r->cfg.fingerprint, current ? now : before);
}

static int read_slot(nova_renewer *r, int slot, nova_bundle *out)
{
    const nova_bundle *source = NULL;
    int ret = r->cfg.load(r->cfg.storage, slot, &source);
    if (ret != 1) {
        return ret;
    }
    ret = copy_bundle(out, source);
    return ret ? ret : 1;
}

static int trust_anchors(nova_renewer *r, const nova_bundle *bound, int64_t now,
    nova_renewal_anchor anchors[NOVA_RENEWAL_MAX_ANCHORS], size_t *count)
{
    anchors[0] = (nova_renewal_anchor){bound->ca_cert, bound->ca_cert_len};
    *count = 1;
    if (r->cfg.anchors && r->cfg.anchors(r->cfg.anchors_ctx, bound->ca_cert,
            bound->ca_cert_len, now, anchors, count)) {
        return -1;
    }
    if (!*count || *count > NOVA_RENEWAL_MAX_ANCHORS) {
        return -1;
    }
    for (size_t i = 0; i < *count; i++) {
        if (!anchors[i].der || !anchors[i].len) {
            return -1;
        }
    }
    return 0;
}

static int read_pair(nova_renewer *r, int64_t now, nova_bundle *bound,
    int64_t *bound_expiry, nova_bundle *pending, int64_t *pending_expiry)
{
    int ret = read_slot(r, NOVA_RENEWER_BOUND, bound);
    if (ret != 1) {
        return ret == -2 ? 0 : ret;
    }
    if (validate(r, bound, now, 0, bound_expiry)) {
        nova_bundle_free(bound);
        return 0;
    }
    ret = read_slot(r, NOVA_RENEWER_PENDING, pending);
    if (ret == 1) {
        nova_renewal_anchor anchors[NOVA_RENEWAL_MAX_ANCHORS];
        size_t count = 0;
        size_t index = 0;
        int invalid = trust_anchors(r, bound, now, anchors, &count);
        if (!invalid) {
            for (; index < count; index++) {
                if (anchors[index].len == pending->ca_cert_len &&
                    !memcmp(anchors[index].der, pending->ca_cert, pending->ca_cert_len)) {
                    break;
                }
            }
        }
        if (invalid || index == count || validate(r, pending, now, 1, pending_expiry) ||
            strcmp(pending->node_id, bound->node_id) || *pending_expiry <= *bound_expiry) {
            nova_bundle_free(pending);
        }
    }
    return 1;
}

static uint64_t mono(nova_renewer *r)
{
    return r->cfg.monotonic(r->cfg.clock);
}

static int random_number(nova_renewer *r, uint32_t max, uint32_t *out)
{
    uint8_t bytes[8];
    uint64_t value = 0;
    if (wc_RNG_GenerateBlock(r->cfg.rng, bytes, sizeof(bytes)) != 0) {
        return -1;
    }
    for (size_t i = 0; i < sizeof(bytes); i++) {
        value |= (uint64_t)bytes[i] << (8 * i);
    }
    *out = (uint32_t)(value % ((uint64_t)max + 1));
    return 0;
}

static void delay(nova_renewer *r, int64_t now, int unavailable)
{
    uint32_t jitter = 0;
    int ok = random_number(r, 600, &jitter) == 0;
    uint32_t seconds = nova_renewal_retry_delay(unavailable, jitter, ok);
    nova_renewal_timer_start(&r->retry, now, mono(r), seconds);
    r->retry_set = 1;
}

nova_renewer *nova_renewer_new(const nova_renewer_config *cfg)
{
    nova_renewer *r;
    char fingerprint[NOVA_FINGERPRINT_SIZE];
    if (!cfg || !cfg->load || !cfg->save || !cfg->erase || !cfg->rng || !cfg->key_der ||
        !cfg->key_len || !cfg->fingerprint || !cfg->wall || !cfg->monotonic ||
        nova_identity_fingerprint(cfg->key_der, cfg->key_len, fingerprint) ||
        strcmp(fingerprint, cfg->fingerprint)) {
        return NULL;
    }
    r = XMALLOC(sizeof(*r), NULL, TEMP);
    if (!r) {
        return NULL;
    }
    memset(r, 0, sizeof(*r));
    r->cfg = *cfg;
    return r;
}

void nova_renewer_free(nova_renewer *r)
{
    if (!r) {
        return;
    }
    nova_bundle_free(&r->snapshot);
    nova_bundle_free(&r->aside);
    XFREE(r, NULL, TEMP);
}

int nova_renewer_dial(nova_renewer *r, int64_t now, nova_renewer_credentials *creds)
{
    nova_bundle bound = {0};
    nova_bundle pending = {0};
    int64_t old_expiry = 0;
    int64_t new_expiry = 0;
    int ret;
    if (!r || !creds) {
        return -1;
    }
    memset(creds, 0, sizeof(*creds));
    nova_bundle_free(&r->snapshot);
    r->has_snapshot = 0;
    ret = read_pair(r, now, &bound, &old_expiry, &pending, &new_expiry);
    if (ret != 1) {
        goto done;
    }
    if (pending.node_id && !(r->has_aside && equal_bundle(&pending, &r->aside) &&
        old_expiry > now)) {
        r->snapshot = pending;
        memset(&pending, 0, sizeof(pending));
        r->snapshot_slot = NOVA_RENEWER_PENDING;
        r->snapshot_expiry = new_expiry;
    } else {
        r->snapshot = bound;
        memset(&bound, 0, sizeof(bound));
        r->snapshot_slot = NOVA_RENEWER_BOUND;
        r->snapshot_expiry = old_expiry;
    }
    r->has_snapshot = 1;
    creds->bundle = &r->snapshot;
    creds->slot = r->snapshot_slot;
    creds->not_after = r->snapshot_expiry;
done:
    nova_bundle_free(&bound);
    nova_bundle_free(&pending);
    return ret;
}

int nova_renewer_accepted(nova_renewer *r)
{
    nova_bundle bound = {0};
    nova_bundle pending = {0};
    int64_t old_expiry = 0;
    int64_t new_expiry = 0;
    int ret = 0;
    if (!r || !r->has_snapshot || r->snapshot_slot != NOVA_RENEWER_PENDING) {
        return 0;
    }
    if (read_pair(r, r->cfg.wall(r->cfg.clock), &bound, &old_expiry, &pending,
            &new_expiry) != 1 || !pending.node_id || !equal_bundle(&r->snapshot, &pending)) {
        goto done;
    }
    if (r->cfg.save(r->cfg.storage, NOVA_RENEWER_BOUND, &pending)) {
        ret = -1;
        goto done;
    }
    (void)r->cfg.erase(r->cfg.storage, NOVA_RENEWER_PENDING);
    ret = 1;
done:
    nova_bundle_free(&bound);
    nova_bundle_free(&pending);
    return ret;
}

int nova_renewer_refused(nova_renewer *r, int64_t now)
{
    nova_bundle bound = {0};
    nova_bundle pending = {0};
    int64_t old_expiry = 0;
    int64_t new_expiry = 0;
    int ret = 0;
    if (!r || !r->has_snapshot || r->snapshot_slot != NOVA_RENEWER_PENDING ||
        (r->has_aside && equal_bundle(&r->snapshot, &r->aside))) {
        return 0;
    }
    if (read_pair(r, now, &bound, &old_expiry, &pending, &new_expiry) != 1 ||
        !pending.node_id || !equal_bundle(&r->snapshot, &pending) || old_expiry <= now) {
        goto done;
    }
    nova_bundle_free(&r->aside);
    r->aside = pending;
    memset(&pending, 0, sizeof(pending));
    r->has_aside = 1;
    delay(r, now, 1);
    ret = 1;
done:
    nova_bundle_free(&bound);
    nova_bundle_free(&pending);
    return ret;
}

void nova_renewer_force(nova_renewer *r)
{
    if (r) {
        r->forced = 1;
    }
}

int nova_renewer_poll(nova_renewer *r, uint64_t minor, int64_t now,
    const nova_env_t *env, char *out, size_t cap)
{
    nova_bundle bound = {0};
    nova_bundle pending = {0};
    int64_t old_expiry = 0;
    int64_t new_expiry = 0;
    int ret;
    if (!r || !env || !out) {
        return -1;
    }
    if (minor < 12) {
        return 0;
    }
    if (r->flight) {
        if (!nova_renewal_timer_expired(&r->deadline, now, mono(r))) {
            return 0;
        }
        r->flight = 0;
        delay(r, now, 1);
    }
    if (r->prepared) {
        return 0;
    }
    if (r->retry_set) {
        if (!nova_renewal_timer_expired(&r->retry, now, mono(r))) {
            return 0;
        }
        r->retry_set = 0;
    }
    ret = read_pair(r, now, &bound, &old_expiry, &pending, &new_expiry);
    if (ret != 1) {
        if (ret < 0) {
            delay(r, now, 1);
        }
        goto done;
    }
    if (!r->jitter_set) {
        if (random_number(r, 43200, &r->jitter)) {
            ret = -1;
            delay(r, now, 1);
            goto done;
        }
        r->jitter_set = 1;
    }
    if (pending.node_id && !(r->has_aside && equal_bundle(&pending, &r->aside))) {
        old_expiry = new_expiry;
    }
    ret = 0;
    if (!r->forced && !nova_renewal_due(minor, now, old_expiry, r->jitter)) {
        goto done;
    }
    if (nova_renewal_nonce(r->cfg.rng, r->nonce, sizeof(r->nonce)) ||
        nova_ulid(r->id, env->now_ms, env->random)) {
        ret = -1;
        delay(r, now, 1);
        goto done;
    }
    ret = nova_renewal_request(r->cfg.rng, env, r->cfg.key_der, r->cfg.key_len,
        r->nonce, out, cap);
    if (ret < 0) {
        delay(r, now, 1);
        goto done;
    }
    r->forced = 0;
    r->prepared = 1;
done:
    nova_bundle_free(&bound);
    nova_bundle_free(&pending);
    return ret;
}

void nova_renewer_sent(nova_renewer *r, int64_t now)
{
    if (r && r->prepared) {
        r->prepared = 0;
        r->flight = 1;
        nova_renewal_timer_start(&r->deadline, now, mono(r), 120);
    }
}

static int unrelated(const nova_renewer *r, const char *json, size_t len)
{
    cJSON *root;
    const cJSON *type;
    const cJSON *ref;
    int result = 0;
    if (!json || !len || len > NOVA_RENEWAL_REPLY_MAX) {
        return 0;
    }
    root = nova_json_parse_object(json, len);
    if (!root) {
        return 0;
    }
    type = cJSON_GetObjectItemCaseSensitive(root, "type");
    ref = cJSON_GetObjectItemCaseSensitive(root, "ref");
    if (cJSON_IsString(type) && !(type->type & NOVA_EMBEDDED_NUL)) {
        if (strcmp(type->valuestring, "cert.renew.result") || !cJSON_IsString(ref) ||
            (ref->type & NOVA_EMBEDDED_NUL) || strcmp(ref->valuestring, r->id)) {
            result = 1;
        }
    }
    cJSON_Delete(root);
    return result;
}

int nova_renewer_reply(nova_renewer *r, const char *json, size_t len, int64_t now)
{
    nova_bundle bound = {0};
    nova_renewal_result result = {0};
    nova_renewal_pin pin;
    nova_renewal_anchor anchors[NOVA_RENEWAL_MAX_ANCHORS];
    size_t anchor_count = 0;
    int64_t expiry;
    int ret;
    if (!r || !r->flight || unrelated(r, json, len)) {
        return NOVA_RENEWER_IGNORED;
    }
    if (nova_renewal_timer_expired(&r->deadline, now, mono(r))) {
        r->flight = 0;
        delay(r, now, 1);
        return NOVA_RENEWER_IGNORED;
    }
    ret = read_slot(r, NOVA_RENEWER_BOUND, &bound);
    if (ret != 1 || validate(r, &bound, now, 0, &expiry)) {
        r->flight = 0;
        delay(r, now, 1);
        nova_bundle_free(&bound);
        return NOVA_RENEWER_FAILED;
    }
    if (trust_anchors(r, &bound, now, anchors, &anchor_count)) {
        r->flight = 0;
        delay(r, now, 1);
        nova_bundle_free(&bound);
        return NOVA_RENEWER_FAILED;
    }
    pin = (nova_renewal_pin){bound.ca_cert, bound.ca_cert_len, bound.node_id,
        r->cfg.fingerprint, expiry, anchors, anchor_count};
    ret = nova_renewal_parse(json, len, r->id, &pin, r->nonce, now, &result);
    nova_bundle_free(&bound);
    if (ret == NOVA_RENEWAL_IGNORED) {
        return NOVA_RENEWER_IGNORED;
    }
    r->flight = 0;
    if (ret == NOVA_RENEWAL_OK) {
        if (r->cfg.save(r->cfg.storage, NOVA_RENEWER_PENDING, &result.bundle)) {
            delay(r, now, 1);
            ret = NOVA_RENEWER_FAILED;
        } else {
            ret = NOVA_RENEWER_STORED;
        }
    } else if (ret == NOVA_RENEWAL_REFUSED || ret == NOVA_RENEWAL_REFUSED_UNAVAILABLE) {
        delay(r, now, ret == NOVA_RENEWAL_REFUSED_UNAVAILABLE);
        ret = NOVA_RENEWER_FAILED;
    } else {
        delay(r, now, 1);
        ret = NOVA_RENEWER_INVALID;
    }
    nova_renewal_result_free(&result);
    return ret;
}

void nova_renewer_disconnected(nova_renewer *r, int64_t now)
{
    if (r && (r->prepared || r->flight)) {
        r->prepared = 0;
        r->flight = 0;
        delay(r, now, 1);
    }
}
