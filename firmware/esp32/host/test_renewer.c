#define _POSIX_C_SOURCE 200809L
#include "nova/renewer.h"
#include "cJSON.h"
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static size_t alloc_calls;
static size_t fail_at;
static int did_fail;
static size_t live_allocations;

static void *tracked_malloc(size_t size)
{
    alloc_calls++;
    if (fail_at && alloc_calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    void *p = malloc(size);
    if (p) {
        live_allocations++;
    }
    return p;
}

static void tracked_free(void *p)
{
    if (p) {
        assert(live_allocations);
        live_allocations--;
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
    alloc_calls++;
    if (fail_at && alloc_calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    return realloc(p, size);
}

struct storage {
    nova_bundle slot[2];
    int present[2];
    int operation;
    int cut_at;
    int cut_after;
    int64_t wall;
    uint64_t monotonic;
};

static void clear(nova_bundle *b)
{
    free(b->node_id);
    for (size_t i = 0; i < b->core_addrs_count; i++) {
        free(b->core_addrs[i]);
    }
    free(b->core_addrs);
    free(b->ca_cert);
    free(b->client_cert);
    memset(b, 0, sizeof(*b));
}

static void copy(nova_bundle *to, const nova_bundle *from)
{
    memset(to, 0, sizeof(*to));
    to->node_id = strdup(from->node_id);
    to->core_addrs_count = from->core_addrs_count;
    to->core_addrs = calloc(from->core_addrs_count, sizeof(char *));
    to->ca_cert = malloc(from->ca_cert_len);
    to->client_cert = malloc(from->client_cert_len);
    assert(to->node_id && to->core_addrs && to->ca_cert && to->client_cert);
    for (size_t i = 0; i < from->core_addrs_count; i++) {
        to->core_addrs[i] = strdup(from->core_addrs[i]);
        assert(to->core_addrs[i]);
    }
    to->ca_cert_len = from->ca_cert_len;
    to->client_cert_len = from->client_cert_len;
    memcpy(to->ca_cert, from->ca_cert, to->ca_cert_len);
    memcpy(to->client_cert, from->client_cert, to->client_cert_len);
}

static const uint8_t *additional_ca;
static size_t additional_ca_len;

static int trusted(void *ctx, const uint8_t *bound, size_t bound_len, int64_t now,
    nova_renewal_anchor *out, size_t *count)
{
    (void)ctx;
    (void)now;
    out[0] = (nova_renewal_anchor){bound, bound_len};
    out[1] = (nova_renewal_anchor){additional_ca, additional_ca_len};
    *count = 2;
    return 0;
}

static int load(void *ctx, int slot, const nova_bundle **out)
{
    struct storage *s = ctx;
    *out = s->present[slot] ? &s->slot[slot] : NULL;
    return s->present[slot];
}

static int save(void *ctx, int slot, const nova_bundle *record)
{
    struct storage *s = ctx;
    nova_bundle tmp;
    s->operation++;
    if (s->operation == s->cut_at && !s->cut_after) {
        return -1;
    }
    copy(&tmp, record);
    clear(&s->slot[slot]);
    s->slot[slot] = tmp;
    s->present[slot] = 1;
    return s->operation == s->cut_at ? -1 : 0;
}

static int erase(void *ctx, int slot)
{
    struct storage *s = ctx;
    s->operation++;
    if (s->operation == s->cut_at && !s->cut_after) {
        return -1;
    }
    clear(&s->slot[slot]);
    s->present[slot] = 0;
    return s->operation == s->cut_at ? -1 : 0;
}

static int64_t wall(void *ctx)
{
    return ((struct storage *)ctx)->wall;
}

static uint64_t monotonic(void *ctx)
{
    return ((struct storage *)ctx)->monotonic;
}

static void reset_storage(struct storage *s, const nova_bundle *bound,
    const nova_bundle *pending)
{
    clear(&s->slot[0]);
    clear(&s->slot[1]);
    copy(&s->slot[0], bound);
    s->present[0] = 1;
    s->present[1] = 0;
    if (pending) {
        copy(&s->slot[1], pending);
        s->present[1] = 1;
    }
    s->operation = 0;
    s->cut_at = 0;
    s->cut_after = 0;
    s->monotonic = 0;
}

static void hex_write(FILE *f, const uint8_t *bytes, size_t len)
{
    for (size_t i = 0; i < len; i++) {
        assert(fprintf(f, "%02x", bytes[i]) == 2);
    }
    assert(fputc('\n', f) != EOF);
    assert(fflush(f) == 0);
}

static int hex_digit(char c)
{
    return c <= '9' ? c - '0' : c - 'a' + 10;
}

static uint8_t *read_hex(FILE *f, size_t *len)
{
    char *line = NULL;
    size_t cap = 0;
    ssize_t n = getline(&line, &cap, f);
    assert(n > 0 && line[n - 1] == '\n' && (n - 1) % 2 == 0);
    *len = (size_t)(n - 1) / 2;
    uint8_t *bytes = malloc(*len);
    assert(bytes);
    for (size_t i = 0; i < *len; i++) {
        bytes[i] = (uint8_t)(16 * hex_digit(line[2 * i]) + hex_digit(line[2 * i + 1]));
    }
    free(line);
    return bytes;
}

static pid_t fixture(FILE **input, FILE **output)
{
    int to_child[2];
    int from_child[2];
    assert(pipe(to_child) == 0 && pipe(from_child) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert(dup2(to_child[0], STDIN_FILENO) >= 0);
        assert(dup2(from_child[1], STDOUT_FILENO) >= 0);
        close(to_child[0]);
        close(to_child[1]);
        close(from_child[0]);
        close(from_child[1]);
        execl("interop/target/debug/renewer_fixture", "renewer_fixture", (char *)NULL);
        _exit(127);
    }
    close(to_child[0]);
    close(from_child[1]);
    *input = fdopen(to_child[1], "w");
    *output = fdopen(from_child[0], "r");
    assert(*input && *output);
    return pid;
}

static char *reply(FILE *to, FILE *from, const char *request)
{
    cJSON *root = cJSON_Parse(request);
    const cJSON *payload = cJSON_GetObjectItemCaseSensitive(root, "payload");
    const cJSON *nonce = cJSON_GetObjectItemCaseSensitive(payload, "nonce");
    const cJSON *id = cJSON_GetObjectItemCaseSensitive(root, "id");
    char *line = NULL;
    size_t cap = 0;
    assert(cJSON_IsString(nonce) && cJSON_IsString(id));
    assert(fprintf(to, "%s\n%s\n", nonce->valuestring, id->valuestring) > 0);
    assert(fflush(to) == 0);
    cJSON_Delete(root);
    assert(getline(&line, &cap, from) > 0);
    line[strcspn(line, "\n")] = '\0';
    return line;
}

static void refusal(const char *request, const char *reason, char *out, size_t cap)
{
    cJSON *root = cJSON_Parse(request);
    const cJSON *id = cJSON_GetObjectItemCaseSensitive(root, "id");
    assert(cJSON_IsString(id));
    int n = snprintf(out, cap, "{\"type\":\"cert.renew.result\",\"ref\":\"%s\","
        "\"payload\":{\"reason\":\"%s\"}}", id->valuestring, reason);
    assert(n > 0 && (size_t)n < cap);
    cJSON_Delete(root);
}

static void run(void)
{
    WC_RNG rng;
    uint8_t key[NOVA_IDENTITY_KEY_DER_MAX];
    uint8_t csr[NOVA_IDENTITY_CSR_DER_MAX];
    char fingerprint[NOVA_FINGERPRINT_SIZE];
    char request[2 * NOVA_IDENTITY_CSR_DER_MAX + 2048];
    size_t key_len;
    size_t csr_len;
    FILE *to;
    FILE *from;
    char *line = NULL;
    size_t line_cap = 0;
    size_t ca_len;
    size_t cert_len[4];
    uint8_t *cert[4];
    struct storage s = {0};
    nova_renewer_credentials creds;
    nova_env_t env = {0, {0}, "esp-test", NULL};
    assert(wc_InitRng(&rng) == 0);
    assert(nova_identity_generate(&rng, key, sizeof(key), &key_len) == 0);
    assert(nova_identity_fingerprint(key, key_len, fingerprint) == 0);
    assert(nova_identity_csr(&rng, key, key_len, csr, sizeof(csr), &csr_len) == 0);
    pid_t pid = fixture(&to, &from);
    hex_write(to, csr, csr_len);
    assert(getline(&line, &line_cap, from) > 0);
    int64_t now = strtoll(line, NULL, 10);
    free(line);
    uint8_t *ca = read_hex(from, &ca_len);
    for (size_t i = 0; i < 4; i++) {
        cert[i] = read_hex(from, &cert_len[i]);
    }
    size_t next_ca_len, next_cert_len;
    uint8_t *next_ca = read_hex(from, &next_ca_len);
    uint8_t *next_cert = read_hex(from, &next_cert_len);
    char *addresses[] = {"localhost:1234"};
    nova_bundle records[4];
    for (size_t i = 0; i < 4; i++) {
        records[i] = (nova_bundle){"esp-test", addresses, 1, ca, ca_len, cert[i], cert_len[i]};
    }
    copy(&s.slot[NOVA_RENEWER_BOUND], &records[0]);
    s.present[NOVA_RENEWER_BOUND] = 1;
    s.wall = now;
    nova_renewer_config cfg = {&s, load, save, erase, &rng, key, key_len, fingerprint,
        wall, monotonic, &s, NULL, NULL};
    additional_ca = next_ca;
    additional_ca_len = next_ca_len;
    nova_renewer *r = nova_renewer_new(&cfg);
    assert(r);
    assert(fprintf(to, "MODE_B\n") > 0 && fflush(to) == 0);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    char *next_reply = reply(to, from, request);
    assert(nova_renewer_reply(r, next_reply, strlen(next_reply), now) == NOVA_RENEWER_INVALID);
    assert(!s.present[NOVA_RENEWER_PENDING]);
    free(next_reply);
    nova_renewer_free(r);
    cfg.anchors = trusted;
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    next_reply = reply(to, from, request);
    assert(nova_renewer_reply(r, next_reply, strlen(next_reply), now) == NOVA_RENEWER_STORED);
    assert(s.slot[NOVA_RENEWER_PENDING].client_cert_len == next_cert_len &&
        !memcmp(s.slot[NOVA_RENEWER_PENDING].client_cert, next_cert, next_cert_len));
    free(next_reply);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_PENDING);
    assert(nova_renewer_accepted(r) == 1);
    nova_renewer_free(r);
    assert(fprintf(to, "MODE_A\n") > 0 && fflush(to) == 0);
    reset_storage(&s, &records[0], NULL);
    cfg.anchors = NULL;
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    assert(nova_renewer_poll(r, 11, now, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) == 0);
    nova_renewer_sent(r, now);
    char *response = reply(to, from, request);
    assert(nova_renewer_reply(r, response, strlen(response), now) == NOVA_RENEWER_STORED);
    free(response);
    assert(s.present[NOVA_RENEWER_PENDING]);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_PENDING);
    assert(nova_renewer_refused(r, now) == 1);
    assert(nova_renewer_refused(r, now) == 0);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    nova_renewer_free(r);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_PENDING);
    assert(nova_renewer_accepted(r) == 1);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    assert(!s.present[NOVA_RENEWER_PENDING]);
    nova_renewer_free(r);
    for (int step = 1; step <= 2; step++) {
        for (int after = 0; after <= 1; after++) {
            clear(&s.slot[0]);
            clear(&s.slot[1]);
            copy(&s.slot[0], &records[0]);
            copy(&s.slot[1], &records[1]);
            s.present[0] = 1;
            s.present[1] = 1;
            s.operation = 0;
            s.cut_at = step;
            s.cut_after = after;
            r = nova_renewer_new(&cfg);
            assert(r);
            assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == 1);
            (void)nova_renewer_accepted(r);
            nova_renewer_free(r);
            s.cut_at = 0;
            r = nova_renewer_new(&cfg);
            assert(r);
            assert(nova_renewer_dial(r, now, &creds) == 1);
            if (creds.slot == NOVA_RENEWER_PENDING) {
                assert(nova_renewer_accepted(r) == 1);
            }
            assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
            nova_renewer_free(r);
        }
    }
    for (int after = 0; after <= 1; after++) {
        reset_storage(&s, &records[0], NULL);
        r = nova_renewer_new(&cfg);
        assert(r);
        assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
        nova_renewer_sent(r, now);
        response = reply(to, from, request);
        s.cut_at = 1;
        s.cut_after = after;
        assert(nova_renewer_reply(r, response, strlen(response), now) == NOVA_RENEWER_FAILED);
        free(response);
        nova_renewer_free(r);
        s.cut_at = 0;
        r = nova_renewer_new(&cfg);
        assert(r);
        assert(nova_renewer_dial(r, now, &creds) == 1);
        if (creds.slot == NOVA_RENEWER_BOUND) {
            assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
            nova_renewer_sent(r, now);
            response = reply(to, from, request);
            assert(nova_renewer_reply(r, response, strlen(response), now) ==
                NOVA_RENEWER_STORED);
            free(response);
            assert(nova_renewer_dial(r, now, &creds) == 1);
        }
        assert(creds.slot == NOVA_RENEWER_PENDING);
        assert(nova_renewer_accepted(r) == 1);
        assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
        nova_renewer_free(r);
    }
    reset_storage(&s, &records[0], &records[1]);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) == 0);
    nova_renewer_force(r);
    assert(nova_renewer_poll(r, 11, now, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    nova_renewer_disconnected(r, now);
    assert(nova_renewer_poll(r, 12, now + 4200, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now + 5 * 86400, &env, request, sizeof(request)) > 0);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[3]);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    assert(s.operation == 0 && s.present[1]);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[0]);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    assert(s.operation == 0 && s.present[1]);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[1]);
    s.slot[1].client_cert[0] ^= 1;
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    assert(s.present[1] && s.operation == 0);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[1]);
    s.slot[0].client_cert[0] ^= 1;
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 0);
    assert(s.operation == 0 && s.present[0] && s.present[1]);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[1]);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_PENDING);
    clear(&s.slot[1]);
    copy(&s.slot[1], &records[2]);
    assert(nova_renewer_accepted(r) == 0 && s.operation == 0);
    assert(nova_renewer_refused(r, now) == 0);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], NULL);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    const char *unrelated = "{\"type\":\"cert.renew.result\",\"ref\":\"other\","
        "\"payload\":{\"reason\":\"unavailable\"}}";
    assert(nova_renewer_reply(r, unrelated, strlen(unrelated), now) == NOVA_RENEWER_IGNORED);
    assert(nova_renewer_reply(r, unrelated, strlen(unrelated), now + 121) ==
        NOVA_RENEWER_IGNORED);
    char message[256];
    refusal(request, "unavailable", message, sizeof(message));
    assert(nova_renewer_reply(r, message, strlen(message), now + 1) == NOVA_RENEWER_FAILED);
    nova_renewer_free(r);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    response = reply(to, from, request);
    assert(nova_renewer_reply(r, response, strlen(response), now + 120) ==
        NOVA_RENEWER_IGNORED);
    free(response);
    assert(!s.present[1] && s.operation == 0);
    assert(nova_renewer_poll(r, 12, now + 120 + 3599, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now + 120 + 4200, &env, request, sizeof(request)) > 0);
    nova_renewer_disconnected(r, now + 120 + 4200);
    assert(nova_renewer_poll(r, 12, now - 100000, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now - 100000 + 3599, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now - 100000 + 4200, &env, request, sizeof(request)) > 0);
    nova_renewer_disconnected(r, now);
    s.monotonic += 4200;
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_free(r);
    const char *reasons[] = {"unavailable", "rate_limited", "revoked", "key_mismatch",
        "invalid_csr", "unknown"};
    for (size_t i = 0; i < sizeof(reasons) / sizeof(reasons[0]); i++) {
        char refusal_message[256];
        int seconds = i == 0 ? 4200 : 86400;
        int earliest = i == 0 ? 3600 : 86400;
        reset_storage(&s, &records[0], NULL);
        r = nova_renewer_new(&cfg);
        assert(r);
        assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
        nova_renewer_sent(r, now);
        refusal(request, reasons[i], refusal_message, sizeof(refusal_message));
        assert(nova_renewer_reply(r, refusal_message, strlen(refusal_message), now) ==
            NOVA_RENEWER_FAILED);
        assert(nova_renewer_poll(r, 12, now + earliest - 1, &env, request,
            sizeof(request)) == 0);
        assert(nova_renewer_poll(r, 12, now + seconds, &env, request, sizeof(request)) > 0);
        nova_renewer_free(r);
    }
    reset_storage(&s, &records[0], NULL);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) > 0);
    nova_renewer_sent(r, now);
    response = reply(to, from, request);
    char *number = strchr(response, '[');
    assert(number && number[1] >= '0' && number[1] <= '9');
    number[1] = number[1] == '1' ? '2' : '1';
    assert(nova_renewer_reply(r, response, strlen(response), now) == NOVA_RENEWER_INVALID);
    free(response);
    assert(!s.present[1] && s.operation == 0);
    assert(nova_renewer_poll(r, 12, now + 3599, &env, request, sizeof(request)) == 0);
    assert(nova_renewer_poll(r, 12, now + 4200, &env, request, sizeof(request)) > 0);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], &records[1]);
    r = nova_renewer_new(&cfg);
    assert(r);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_PENDING);
    int64_t pending_expiry = creds.not_after;
    assert(nova_renewer_refused(r, now) == 1);
    assert(nova_renewer_dial(r, now, &creds) == 1 && creds.slot == NOVA_RENEWER_BOUND);
    int64_t bound_expiry = creds.not_after;
    assert(nova_renewer_dial(r, bound_expiry, &creds) == 1 &&
        creds.slot == NOVA_RENEWER_PENDING && creds.not_after == pending_expiry);
    assert(nova_renewer_refused(r, bound_expiry) == 0);
    nova_renewer_free(r);
    reset_storage(&s, &records[0], NULL);
    size_t baseline = live_allocations;
    alloc_calls = 0;
    fail_at = 1;
    assert(nova_renewer_new(&cfg) == NULL);
    fail_at = 0;
    assert(live_allocations == baseline);
    r = nova_renewer_new(&cfg);
    assert(r);
    baseline = live_allocations;
    alloc_calls = 0;
    fail_at = 1;
    assert(nova_renewer_dial(r, now, &creds) < 0);
    fail_at = 0;
    assert(live_allocations == baseline && s.operation == 0);
    nova_renewer_free(r);
    baseline = live_allocations;
    for (size_t nth = 1; ; nth++) {
        alloc_calls = 0;
        did_fail = 0;
        fail_at = nth;
        r = nova_renewer_new(&cfg);
        if (r) {
            int status = nova_renewer_dial(r, now, &creds);
            if (status == 1) {
                assert(creds.slot == NOVA_RENEWER_BOUND);
            }
            nova_renewer_free(r);
        }
        fail_at = 0;
        assert(live_allocations == baseline && s.operation == 0);
        if (!did_fail) {
            assert(r);
            break;
        }
    }
    WC_RNG failed_rng = {0};
    nova_renewer_config bad_cfg = cfg;
    bad_cfg.rng = &failed_rng;
    r = nova_renewer_new(&bad_cfg);
    assert(r);
    assert(nova_renewer_poll(r, 12, now, &env, request, sizeof(request)) < 0);
    assert(nova_renewer_poll(r, 12, now + 4199, &env, request, sizeof(request)) == 0);
    assert(s.operation == 0);
    nova_renewer_free(r);
    clear(&s.slot[0]);
    clear(&s.slot[1]);
    for (size_t i = 0; i < 4; i++) {
        free(cert[i]);
    }
    free(next_cert);
    free(next_ca);
    free(ca);
    fclose(to);
    fclose(from);
    int status;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    wc_FreeRng(&rng);
}

int main(void)
{
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    run();
    wolfSSL_Cleanup();
    assert(live_allocations == 0);
    puts("renewer tests passed");
    return 0;
}
