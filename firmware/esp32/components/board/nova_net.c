#include "nova_net.h"

#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <stdio.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#include "../nova/cert_internal.h"
#include "clock.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "identity_store.h"
#include "identity.h"
#include "renew_store.h"
#include "trust_cache.h"
#include "esp_attr.h"
#include "tailscale.h"
#if NOVA_TAILSCALE
#include "microlink.h"
#endif
#include "lwip/inet.h"
#include "lwip/tcp.h"
#include "nova/identity.h"
#include "nova/trust_store.h"
#include "ui/address_policy.h"
#include "ui/bound_record.h"
#include "ui/record.h"

#define RECORD_CAPACITY 65536u
/* A renewal reply is about 112 KB. */
#define SESSION_KEEP_LIMIT 163840u
#define PSRAM (MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)

static atomic_int is_bound;
static unsigned attempts;
static int used_renewer;
static char renewal_node[BOUND_MAX_TEXT + 1];
static uint8_t *key_data;
static uint8_t *record_data;
static uint8_t *trust_data;
static size_t trust_len;
static nova_session_anchor session_anchors[NOVA_SESSION_MAX_ANCHORS];
static char node[BOUND_MAX_TEXT + 1];
static EXT_RAM_BSS_ATTR char addresses[BOUND_MAX_ADDRS][BOUND_MAX_TEXT + 1];
static char host_name[BOUND_MAX_TEXT + 1];
static uint16_t port;
/* Owned by nova-service: link callbacks and probe steps all run on that task. */
static address_policy policy;
static address_kind attempted_kind;
static int attempt_pending;
static struct sockaddr_in probe_addresses[BOUND_MAX_ADDRS];
static size_t probe_indices[BOUND_MAX_ADDRS], active_probe_index;
static size_t probe_count, probe_cursor;
static int probe_fd = -1;
static uint64_t probe_started;
static size_t address_count;
static int addresses_logged;
static int socket_fd = -1;

typedef struct {
    nova_renewer *renewer;
    renew_store *store;
    uint8_t *key;
    WC_RNG rng;
    int rng_ready;
    char fingerprint[97];
} renew_state;

static renew_state *renewal;

static int64_t now(void *ctx);
static uint64_t ticks_ms(void *ctx);

static void wipe(void *data, size_t length)
{
    volatile uint8_t *p = data;
    while (length--) {
        *p++ = 0;
    }
}

void nova_net_reset_renewer(void)
{
    used_renewer = 0;
    if (!renewal) {
        return;
    }
    nova_renewer_free(renewal->renewer);
    renew_store_free(renewal->store);
    if (renewal->rng_ready) {
        wc_FreeRng(&renewal->rng);
    }
    if (renewal->key) {
        wipe(renewal->key, NOVA_IDENTITY_KEY_DER_MAX);
        free(renewal->key);
    }
    wipe(renewal, sizeof(*renewal));
    free(renewal);
    renewal = NULL;
}

nova_renewer *nova_net_renewer(void)
{
    return renewal ? renewal->renewer : NULL;
}

unsigned nova_net_attempts(void)
{
    return attempts;
}

int nova_net_used_renewer(void)
{
    return used_renewer;
}

const char *nova_net_node(void)
{
    return renewal_node;
}

static uint64_t monotonic_seconds(void *ctx)
{
    return ticks_ms(ctx) / 1000;
}

static int unavailable_anchors(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t at, nova_trust_anchor anchors[3], size_t *count)
{
    (void)bound;
    (void)bound_len;
    (void)record;
    (void)record_len;
    (void)at;
    (void)anchors;
    (void)count;
    return -1;
}

static int board_anchors(void *ctx, const uint8_t *bound, size_t bound_len, int64_t at,
    nova_renewal_anchor *anchors, size_t *count)
{
    nova_trust_anchor result[3];
    size_t result_count = 0;
    (void)ctx;
    if (!trust_data) {
        trust_data = heap_caps_malloc(NOVA_TRUST_RECORD_MAX, PSRAM);
    }
    uint8_t *scratch = heap_caps_malloc(NOVA_TRUST_RECORD_MAX, PSRAM);
    int loaded = IDENTITY_ERROR;
    if (trust_data && scratch) {
        loaded = trust_cache_refresh(trust_data, NOVA_TRUST_RECORD_MAX, &trust_len, scratch,
            identity_store_load);
    }
    free(scratch);
    nova_trust_anchor cached[NOVA_SESSION_MAX_ANCHORS];
    size_t cached_count = 0;
    while (cached_count < NOVA_SESSION_MAX_ANCHORS && session_anchors[cached_count].der) {
        cached[cached_count] = (nova_trust_anchor){session_anchors[cached_count].der,
            session_anchors[cached_count].len};
        cached_count++;
    }
    trust_verify_fn verify = loaded == IDENTITY_OK || loaded == IDENTITY_ABSENT ?
        nova_trust_anchors : unavailable_anchors;
    if (trust_cache_select(bound, bound_len, trust_data, trust_len, at, cached, cached_count,
            result, &result_count, verify)) {
        ESP_LOGW("nova-net", "Trust verification unavailable; using cached anchors");
    }
    for (size_t i = 0; i < result_count; i++) {
        anchors[i] = (nova_renewal_anchor){result[i].der, result[i].len};
    }
    *count = result_count;
    return 0;
}

static void free_session_anchors(void)
{
    for (size_t i = 0; i < NOVA_SESSION_MAX_ANCHORS; i++) {
        free((void *)session_anchors[i].der);
        session_anchors[i] = (nova_session_anchor){0};
    }
}

static int set_session_anchors(nova_session_config *session)
{
    nova_renewal_anchor anchors[NOVA_RENEWAL_MAX_ANCHORS];
    nova_session_anchor staged[NOVA_SESSION_MAX_ANCHORS] = {0};
    size_t count = 0;
    if (board_anchors(NULL, session->ca_der, session->ca_len, now(NULL), anchors, &count)) {
        return -1;
    }
    for (size_t i = 0; i < count; i++) {
        uint8_t *copy = heap_caps_malloc(anchors[i].len, PSRAM);
        if (!copy) {
            for (size_t j = 0; j < i; j++) {
                free((void *)staged[j].der);
            }
            ESP_LOGW("nova-net", "Trust anchor allocation failed; using cached anchors");
            if (session_anchors[0].der && session_anchors[0].len == session->ca_len &&
                !memcmp(session_anchors[0].der, session->ca_der, session->ca_len)) {
                session->anchors = session_anchors;
                size_t cached = 0;
                while (cached < NOVA_SESSION_MAX_ANCHORS && session_anchors[cached].der) {
                    cached++;
                }
                session->anchor_count = cached;
            } else {
                session->anchors = NULL;
                session->anchor_count = 0;
            }
            return 0;
        }
        memcpy(copy, anchors[i].der, anchors[i].len);
        staged[i] = (nova_session_anchor){copy, anchors[i].len};
    }
    free_session_anchors();
    memcpy(session_anchors, staged, sizeof(session_anchors));
    session->anchors = session_anchors;
    session->anchor_count = count;
    return 0;
}

static int create_renewer(void)
{
    renewal = heap_caps_calloc(1, sizeof(*renewal), PSRAM);
    if (!renewal) {
        return -1;
    }
    renewal->store = renew_store_new();
    renewal->key = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX, PSRAM);
    size_t key_length = 0;
    if (!renewal->store || !renewal->key ||
        identity_load(renewal->key, NOVA_IDENTITY_KEY_DER_MAX, &key_length,
                      renewal->fingerprint) != IDENTITY_OK || wc_InitRng(&renewal->rng) != 0) {
        nova_net_reset_renewer();
        return -1;
    }
    renewal->rng_ready = 1;
    nova_renewer_config config = {
        .storage = renewal->store,
        .load = renew_store_load,
        .save = renew_store_save,
        .erase = renew_store_erase,
        .rng = &renewal->rng,
        .key_der = renewal->key,
        .key_len = key_length,
        .fingerprint = renewal->fingerprint,
        .wall = now,
        .monotonic = monotonic_seconds,
        .anchors = board_anchors
    };
    renewal->renewer = nova_renewer_new(&config);
    if (!renewal->renewer) {
        nova_net_reset_renewer();
        return -1;
    }
#if NOVA_RENEW_NOW
    static int forced;
    if (!forced) {
        forced = 1;
        nova_renewer_force(renewal->renewer);
        ESP_LOGW("renewal", "Test build: renewal forced once per boot");
    }
#endif
    return 0;
}

static void release_credentials(void *ctx, nova_link_credentials *credentials)
{
    (void)ctx;
    if (key_data) {
        wipe(key_data, NOVA_IDENTITY_KEY_DER_MAX);
        free(key_data);
        key_data = NULL;
    }
    if (record_data) {
        wipe(record_data, RECORD_CAPACITY);
        free(record_data);
        record_data = NULL;
    }
    wipe(node, sizeof(node));
    wipe(addresses, sizeof(addresses));
    wipe(host_name, sizeof(host_name));
    port = 0;
    if (credentials) {
        wipe(credentials, sizeof(*credentials));
    }
}

static int copy_text(char *dst, bound_slice text)
{
    if (!text.data || !text.length || text.length > BOUND_MAX_TEXT ||
        memchr(text.data, 0, text.length)) {
        return -1;
    }
    memcpy(dst, text.data, text.length);
    dst[text.length] = 0;
    return 0;
}

static int select_address(const char *address)
{
    const char *start = address;
    const char *separator;
    if (*start == '[') {
        start++;
        separator = strchr(start, ']');
        if (!separator || separator[1] != ':') {
            return -1;
        }
    } else {
        separator = strrchr(start, ':');
        if (!separator || memchr(start, ':', (size_t)(separator - start))) {
            return -1;
        }
    }
    size_t length = (size_t)(separator - start);
    if (!length || length > 253) {
        return -1;
    }
    const char *digits = separator + (*address == '[' ? 2 : 1);
    unsigned value = 0;
    if (!*digits) {
        return -1;
    }
    for (const char *p = digits; *p; p++) {
        if (*p < '0' || *p > '9' || value > 6553) {
            return -1;
        }
        value = value * 10 + (unsigned)(*p - '0');
    }
    if (!value || value > 65535) {
        return -1;
    }
    memcpy(host_name, start, length);
    host_name[length] = 0;
    port = (uint16_t)value;
    return 0;
}

static int is_tunnel_address(const char *address)
{
    const char *colon = strchr(address, ':');
    size_t len = colon ? (size_t)(colon - address) : 0;
    char host[16];
    struct in_addr parsed;
    if (!len || len >= sizeof(host)) return 0;
    memcpy(host, address, len);
    host[len] = 0;
    return inet_pton(AF_INET, host, &parsed) == 1 && (ntohl(parsed.s_addr) & 0xffc00000u) == 0x64400000u;
}

static void log_addresses(size_t count)
{
    if (addresses_logged) return;
    unsigned tunnel_count = 0;
    for (size_t i = 0; i < count; ++i) tunnel_count += is_tunnel_address(addresses[i]);
    ESP_LOGI("nova-net", "stored core addresses=%u tunnel=%u", (unsigned)count, tunnel_count);
    addresses_logged = 1;
}

static size_t choose_address(size_t count)
{
    const char *list[BOUND_MAX_ADDRS];
    probe_count = 0;
    for (size_t i = 0; i < count; ++i) {
        list[i] = addresses[i];
        if (address_classify(addresses[i]) == ADDRESS_LAN &&
            !select_address(addresses[i])) {
            struct sockaddr_in candidate = { .sin_family = AF_INET, .sin_port = htons(port) };
            if (inet_pton(AF_INET, host_name, &candidate.sin_addr) == 1) {
                probe_addresses[probe_count] = candidate;
                probe_indices[probe_count++] = i;
            }
        }
    }
    size_t index = address_policy_next(&policy, list, count);
    attempted_kind = address_classify(addresses[index]);
    attempt_pending = 0;
    return index;
}

static void attempt_failed(void)
{
    if (attempt_pending) {
        attempt_pending = 0;
        address_policy_failed(&policy, attempted_kind, ticks_ms(NULL));
    }
}

static int certificate_dates(bound_slice certificate, int64_t *before, int64_t *after)
{
    DecodedCert *cert = heap_caps_malloc(sizeof(*cert), PSRAM);
    if (!cert) {
        return -1;
    }
    int result = nova_cert_parse(cert, certificate.data, certificate.length);
    if (!result) {
        result = nova_cert_date_seconds(cert->beforeDate, cert->beforeDateLen, before);
        if (!result) {
            result = nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, after);
        }
        if (!result && (*before < 0 || *after < *before)) {
            result = -1;
        }
    }
    wc_FreeDecodedCert(cert);
    wipe(cert, sizeof(*cert));
    free(cert);
    return result;
}

static int credentials(void *ctx, nova_link_credentials *out)
{
    (void)ctx;
    if (!out || !atomic_load(&is_bound)) {
        return -1;
    }
    memset(out, 0, sizeof(*out));
    if (!renewal && create_renewer()) {
        goto fallback;
    }
    if (renewal) {
        nova_renewer_credentials selected = {0};
        if (nova_renewer_dial(renewal->renewer, now(NULL), &selected) != 1 ||
            !selected.bundle || !selected.bundle->node_id || !selected.bundle->core_addrs ||
            !selected.bundle->core_addrs_count ||
            selected.bundle->core_addrs_count > BOUND_MAX_ADDRS) {
            goto fallback;
        }
        const nova_bundle *bundle = selected.bundle;
        bound_slice text = {(const uint8_t *)bundle->node_id,
                            strnlen(bundle->node_id, BOUND_MAX_TEXT + 1)};
        if (copy_text(node, text)) {
            goto fallback;
        }
        for (size_t i = 0; i < bundle->core_addrs_count; i++) {
            if (!bundle->core_addrs[i]) {
                goto fallback;
            }
            text = (bound_slice){(const uint8_t *)bundle->core_addrs[i],
                                 strnlen(bundle->core_addrs[i], BOUND_MAX_TEXT + 1)};
            if (copy_text(addresses[i], text)) {
                goto fallback;
            }
        }
        address_count = bundle->core_addrs_count;
        log_addresses(address_count);
        size_t index = choose_address(bundle->core_addrs_count);
        bound_slice cert = {bundle->client_cert, bundle->client_cert_len};
        if (select_address(addresses[index]) ||
            certificate_dates(cert, &out->not_before, &out->not_after)) {
            goto fallback;
        }
        key_data = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX, PSRAM);
        if (!key_data) {
            goto fallback;
        }
        size_t key_length = 0;
        if (identity_store_load(RECORD_KEY, key_data, NOVA_IDENTITY_KEY_DER_MAX, &key_length) !=
            IDENTITY_OK) {
            goto fallback;
        }
        out->node_id = node;
        out->session.host = host_name;
        out->session.ca_der = bundle->ca_cert;
        out->session.ca_len = bundle->ca_cert_len;
        out->session.cert_der = bundle->client_cert;
        out->session.cert_len = bundle->client_cert_len;
        out->session.key_der = key_data;
        out->session.key_len = key_length;
        out->session.step_timeout_ms = 10000;
        out->session.total_timeout_ms = 20000;
        out->session.keep_limit = SESSION_KEEP_LIMIT;
        if (set_session_anchors(&out->session)) {
            goto fallback;
        }
        memcpy(renewal_node, node, strlen(node) + 1);
        used_renewer = 1;
        attempts++;
        return 0;
    }
    goto direct;

fallback:
    release_credentials(NULL, out);
    static int warned;
    if (!warned) {
        warned = 1;
        ESP_LOGW("nova-net", "Renewal unavailable; using stored credentials");
    }
direct:
    key_data = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX, PSRAM);
    record_data = heap_caps_malloc(RECORD_CAPACITY, PSRAM);
    size_t key_length = 0;
    size_t record_length = 0;
    bound_record record = {0};
    if (!key_data || !record_data ||
        identity_store_load(RECORD_BOUND, record_data, RECORD_CAPACITY, &record_length) !=
            IDENTITY_OK ||
        identity_store_load(RECORD_KEY, key_data, NOVA_IDENTITY_KEY_DER_MAX, &key_length) !=
            IDENTITY_OK ||
        !bound_record_decode(&record, record_data, record_length) ||
        copy_text(node, record.node)) {
        goto fail;
    }
    for (size_t i = 0; i < record.count; i++) {
        if (copy_text(addresses[i], record.addresses[i])) {
            goto fail;
        }
    }
    address_count = record.count;
    log_addresses(address_count);
    size_t index = choose_address(record.count);
    if (select_address(addresses[index]) ||
        certificate_dates(record.certificate, &out->not_before, &out->not_after)) {
        goto fail;
    }
    out->node_id = node;
    out->session.host = host_name;
    out->session.ca_der = record.ca.data;
    out->session.ca_len = record.ca.length;
    out->session.cert_der = record.certificate.data;
    out->session.cert_len = record.certificate.length;
    out->session.key_der = key_data;
    out->session.key_len = key_length;
    out->session.step_timeout_ms = 10000;
    out->session.total_timeout_ms = 20000;
    out->session.keep_limit = SESSION_KEEP_LIMIT;
    if (set_session_anchors(&out->session)) {
        goto fail;
    }
    memcpy(renewal_node, node, strlen(node) + 1);
    used_renewer = 0;
    attempts++;
    return 0;

fail:
    ESP_LOGW("nova-net", "Credentials unavailable");
    release_credentials(NULL, out);
    return -1;
}

static int64_t now(void *ctx)
{
    (void)ctx;
    return (int64_t)time(NULL);
}

static uint64_t ticks_ms(void *ctx)
{
    (void)ctx;
    return (uint64_t)esp_timer_get_time() / 1000;
}

static int receive_data(void *ctx, uint8_t *buffer, size_t length)
{
    (void)ctx;
    ssize_t result = recv(socket_fd, buffer, length, 0);
    if (result < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_SESSION_IO_WANT;
    }
    return result < 0 ? NOVA_SESSION_IO_ERROR : (int)result;
}

static int send_data(void *ctx, const uint8_t *buffer, size_t length)
{
    (void)ctx;
    ssize_t result = send(socket_fd, buffer, length, 0);
    if (result < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_SESSION_IO_WANT;
    }
    return result < 0 ? NOVA_SESSION_IO_ERROR : (int)result;
}

static int wait_socket(void *ctx, int writing, uint32_t milliseconds)
{
    (void)ctx;
    fd_set read_set;
    fd_set write_set;
    FD_ZERO(&read_set);
    FD_ZERO(&write_set);
    if (writing) {
        FD_SET(socket_fd, &write_set);
    } else {
        FD_SET(socket_fd, &read_set);
    }
    struct timeval timeout = {milliseconds / 1000, (milliseconds % 1000) * 1000};
    int result = select(socket_fd + 1, &read_set, &write_set, NULL, &timeout);
    return result < 0 && errno != EINTR ? -1 : 0;
}

static int connect_address(const struct addrinfo *address, uint64_t start, uint32_t timeout_ms)
{
    if (ticks_ms(NULL) - start >= timeout_ms) {
        return -1;
    }
    int tunnel_bound = 0;
    int fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
    if (fd < 0) {
        return -1;
    }
    if (address->ai_family == AF_INET) {
        uint32_t dest = ntohl(((const struct sockaddr_in *)address->ai_addr)->sin_addr.s_addr);
        if ((dest & 0xffc00000u) == 0x64400000u) {
#if NOVA_TAILSCALE
            microlink_t *ml = NULL;
            while (ticks_ms(NULL) - start < timeout_ms) {
                ml = tailscale_acquire();
                if (ml && microlink_is_connected(ml)) break;
                if (ml) {
                    microlink_state_t state = microlink_get_state(ml);
                    tailscale_release();
                    ml = NULL;
                    if (state == ML_STATE_NEEDS_LOGIN || state == ML_STATE_AUTH_FAILED) break;
                } else if (ticks_ms(NULL) - start >= 3000) break;
                vTaskDelay(pdMS_TO_TICKS(100));
            }
            uint64_t elapsed = ticks_ms(NULL) - start;
            if (!ml) { close(fd); return -1; }
            if (elapsed >= timeout_ms ||
                microlink_prepare_tcp(ml, dest, timeout_ms - (uint32_t)elapsed) != ESP_OK) {
                tailscale_release(); close(fd); return -1;
            }
            struct sockaddr_in source = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(microlink_get_vpn_ip(ml)) };
            struct ifreq iface = {0};
            int failed = !source.sin_addr.s_addr || microlink_netif_name(ml, iface.ifr_name, sizeof(iface.ifr_name)) != ESP_OK ||
                setsockopt(fd, SOL_SOCKET, SO_BINDTODEVICE, &iface, sizeof(iface)) ||
                bind(fd, (struct sockaddr *)&source, sizeof(source));
            if (!failed) {
                /* A bound socket is a tunnel user even after releasing the handle. */
                tailscale_path(1);
                tunnel_bound = 1;
            }
            tailscale_release();
            if (failed) { close(fd); return -1; }
#else
            close(fd); return -1;
#endif
        }
    }
    if (ticks_ms(NULL) - start >= timeout_ms) {
        close(fd); if (tunnel_bound) tailscale_path(-1); return -1;
    }
    int enabled = 1;
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0 ||
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &enabled, sizeof(enabled))) {
        close(fd);
        if (tunnel_bound) tailscale_path(-1);
        return -1;
    }
    int result = connect(fd, address->ai_addr, address->ai_addrlen);
    if (result < 0 && errno != EINPROGRESS) {
        close(fd);
        if (tunnel_bound) tailscale_path(-1);
        return -1;
    }
    while (result < 0) {
        uint64_t elapsed = ticks_ms(NULL) - start;
        if (elapsed >= timeout_ms) {
            close(fd);
            if (tunnel_bound) tailscale_path(-1);
            return -1;
        }
        uint32_t remaining = timeout_ms - (uint32_t)elapsed;
        struct timeval timeout = {remaining / 1000, (remaining % 1000) * 1000};
        fd_set writes;
        FD_ZERO(&writes);
        FD_SET(fd, &writes);
        result = select(fd + 1, NULL, &writes, NULL, &timeout);
        if (result < 0 && errno == EINTR) {
            continue;
        }
        int error = 0;
        socklen_t length = sizeof(error);
        if (result <= 0 || getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) || error) {
            close(fd);
            if (tunnel_bound) tailscale_path(-1);
            return -1;
        }
    }
    return fd;
}

static int open_socket(void *ctx, const char *host, uint32_t timeout_ms, nova_session_io *io)
{
    (void)ctx;
    uint64_t start = ticks_ms(NULL);
    attempt_pending = 1;
    char service[6];
    snprintf(service, sizeof(service), "%u", (unsigned)port);
    struct addrinfo hints = {0};
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo *results = NULL;
    if (getaddrinfo(host, service, &hints, &results)) {
        ESP_LOGW("nova-net", "Address resolution failed");
        attempt_failed();
        return -1;
    }
    int fd = -1;
    int tunnel = 0;
    for (struct addrinfo *address = results; address; address = address->ai_next) {
        uint32_t dial_timeout = timeout_ms;
        if (address->ai_family == AF_INET) {
            uint32_t ip = ntohl(((const struct sockaddr_in *)address->ai_addr)->sin_addr.s_addr);
            tunnel = (ip & 0xffc00000u) == 0x64400000u;
#if NOVA_TAILSCALE
            int have_tunnel = 0;
            for (size_t i = 0; i < address_count; ++i) {
                if (is_tunnel_address(addresses[i])) have_tunnel = 1;
            }
            if (have_tunnel && ((ip & 0xff000000u) == 0x0a000000u || (ip & 0xfff00000u) == 0xac100000u || (ip & 0xffff0000u) == 0xc0a80000u) && dial_timeout > 5000) dial_timeout = 5000;
#endif
        }
        fd = connect_address(address, start, dial_timeout);
        if (fd >= 0) {
            break;
        }
    }
    freeaddrinfo(results);
    if (fd < 0) {
        tailscale_path(-1);
        attempt_failed();
        return -1;
    }
    tailscale_path(tunnel);
    socket_fd = fd;
    *io = (nova_session_io){receive_data, send_data, now, ticks_ms, wait_socket, NULL};
    return 0;
}

static void close_socket(void *ctx, nova_session_io *io)
{
    (void)ctx;
    (void)io;
    if (socket_fd >= 0) {
        attempt_failed();
        close(socket_fd);
        socket_fd = -1;
        tailscale_path(-1);
    }
}

static int clock_valid(void *ctx)
{
    (void)ctx;
    return board_clock_valid();
}

static int random_bytes(void *ctx, uint8_t *buffer, size_t length)
{
    (void)ctx;
    esp_fill_random(buffer, length);
    return 0;
}

static void idle(void *ctx, uint32_t milliseconds)
{
    (void)ctx;
    TickType_t delay = pdMS_TO_TICKS(milliseconds);
    vTaskDelay(delay ? delay : 1);
}

void nova_net_fill(nova_link_config *config)
{
    if (!config) {
        return;
    }
    config->credentials = credentials;
    config->release = release_credentials;
    config->open = open_socket;
    config->close = close_socket;
    config->clock_valid = clock_valid;
    config->now = now;
    config->ticks_ms = ticks_ms;
    config->random = random_bytes;
    config->idle = idle;
}

void nova_net_set_bound(int bound)
{
    atomic_store(&is_bound, !!bound);
}

void nova_net_connected(void)
{
    attempt_pending = 0;
    address_policy_connected(&policy, attempted_kind, ticks_ms(NULL));
}

static void probe_close(void)
{
    if (probe_fd >= 0) {
        close(probe_fd);
        probe_fd = -1;
    }
}

void nova_net_new_network(void)
{
    probe_close();
    probe_count = probe_cursor = 0;
    attempt_pending = 0;
    address_policy_network(&policy, ticks_ms(NULL));
}

int nova_net_probe_step(int allowed)
{
    uint64_t now_ms = ticks_ms(NULL);
    if (!allowed) {
        probe_close();
        return 0;
    }
    if (probe_fd < 0) {
        if (!probe_count || !address_policy_probe_due(&policy, now_ms)) return 0;
        size_t index = address_probe_next(&probe_cursor, probe_count);
        active_probe_index = probe_indices[index];
        const struct sockaddr_in *probe_address = &probe_addresses[index];
        probe_fd = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
        if (probe_fd < 0) goto failed;
        int flags = fcntl(probe_fd, F_GETFL, 0);
        if (flags < 0 || fcntl(probe_fd, F_SETFL, flags | O_NONBLOCK) < 0) goto failed;
        probe_started = now_ms;
        int result = connect(probe_fd, (const struct sockaddr *)probe_address, sizeof(*probe_address));
        if (result == 0) goto reachable;
        if (errno != EINPROGRESS && errno != EWOULDBLOCK) goto failed;
        return 0;
    }
    if (now_ms - probe_started >= 1000) goto failed;
    fd_set writes;
    FD_ZERO(&writes);
    FD_SET(probe_fd, &writes);
    struct timeval timeout = {0, 0};
    int result = select(probe_fd + 1, NULL, &writes, NULL, &timeout);
    if (result < 0 && errno == EINTR) return 0;
    if (result < 0) goto failed;
    if (!result) return 0;
    int error = 0;
    socklen_t length = sizeof(error);
    if (getsockopt(probe_fd, SOL_SOCKET, SO_ERROR, &error, &length) || error) goto failed;
reachable:
    probe_close();
    address_policy_probe(&policy, (int)active_probe_index, now_ms);
    ESP_LOGI("nova-net", "home address reachable, switching");
    return 1;
failed:
    probe_close();
    address_policy_probe(&policy, -1, now_ms);
    ESP_LOGI("nova-net", "probe failed");
    return 0;
}
