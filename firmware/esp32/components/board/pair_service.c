#include "pair_service.h"
#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#include "clock.h"
#include "crypto_lock.h"
#include "identity.h"
#include "identity_store.h"
#include "unlink.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_mac.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/queue.h"
#include "freertos/task.h"
#include "lwip/inet.h"
#include "nova/pair_tls.h"
#include "ui/bound_record.h"
#include "ui/lan.h"
#include "ui/pair_policy.h"
#include "ui/record.h"
#include "wolfssl/wolfcrypt/sha512.h"
#include "wolfssl/wolfcrypt/hash.h"

#define BOUND_CAPACITY (65536u - RECORD_HEADER_SIZE)
#define PAIR_PORT 7444

static uint32_t network_ip;
static uint32_t network_version;
static portMUX_TYPE network_lock = portMUX_INITIALIZER_UNLOCKED;
static atomic_uint_fast32_t retry_version;
static QueueHandle_t events;
static TaskHandle_t task;

typedef struct {
    uint8_t *key;
    size_t key_len;
    uint8_t *bound_data;
    size_t bound_len;
    bound_record bound;
    char ca_fingerprint[97];
    char cert_fingerprint[97];
    pair_event event;
    WC_RNG rng;
    int rng_ready;
    int fd;
    uint32_t version;
    int committed;
} service_state;

static void wipe(void *data, size_t size)
{
    volatile uint8_t *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static void network_snapshot(uint32_t *version, uint32_t *ip)
{
    portENTER_CRITICAL(&network_lock);
    *version = network_version;
    *ip = network_ip;
    portEXIT_CRITICAL(&network_lock);
}

static int online(uint32_t version)
{
    uint32_t current;
    uint32_t ip;
    network_snapshot(&current, &ip);
    return ip != 0 && current == version;
}

static void publish(service_state *s, pair_event_state state, pair_event_error error)
{
    s->event.state = state;
    s->event.error = error;
    s->event.generation = s->version;
    if (xQueueSend(events, &s->event, 0) != pdTRUE) {
        ESP_LOGW("pair", "Event queue full");
    }
}

static void high_water(void)
{
    ESP_LOGI("pair", "stack high-water bytes=%u", (unsigned)uxTaskGetStackHighWaterMark(NULL));
}

static int hash_hex(bound_slice slice, char out[97])
{
    static const char digits[] = "0123456789abcdef";
    uint8_t hash[48];
    if (wc_Sha384Hash(slice.data, (word32)slice.length, hash) != 0) return 0;
    for (size_t i = 0; i < sizeof hash; i++) {
        out[2 * i] = digits[hash[i] >> 4];
        out[2 * i + 1] = digits[hash[i] & 15];
    }
    out[96] = 0;
    return 1;
}

static int parse_bound(service_state *s)
{
    if (!bound_record_decode(&s->bound, s->bound_data, s->bound_len) ||
        !hash_hex(s->bound.ca, s->ca_fingerprint) ||
        !hash_hex(s->bound.certificate, s->cert_fingerprint)) return 0;
    memcpy(s->event.node_id, s->bound.node.data, s->bound.node.length);
    s->event.node_id[s->bound.node.length] = 0;
    return 1;
}

static int load_records(service_state *s, int *bound)
{
    int key = identity_load(s->key, NOVA_IDENTITY_KEY_DER_MAX, &s->key_len,
                            s->event.fingerprint);
    int saved = identity_store_load(RECORD_BOUND, s->bound_data, BOUND_CAPACITY, &s->bound_len);
    if (saved == IDENTITY_OK && !parse_bound(s)) saved = IDENTITY_CORRUPT;
    pair_load_decision decision = pair_policy_load(key, saved);
    if (decision == PAIR_STORAGE_ERROR) return 0;
    if (decision == PAIR_CREATE_KEY || decision == PAIR_FINISH_UNLINK) {
        if (!unlink_leftovers()) {
            ESP_LOGW("pair", "Unlink cleanup failed; cannot create key");
            return 0;
        }
        if (identity_create(&s->rng, s->key, NOVA_IDENTITY_KEY_DER_MAX, &s->key_len,
                            s->event.fingerprint) != IDENTITY_OK) return 0;
        high_water();
    }
    *bound = decision == PAIR_ALREADY_BOUND;
    return 1;
}

static int make_name(pair_event *event)
{
    uint8_t mac[6];
    if (esp_read_mac(mac, ESP_MAC_WIFI_STA) != ESP_OK) return 0;
    return pair_device_name(event->name, sizeof event->name, mac[4], mac[5],
                            event->fingerprint);
}

static int set_address(pair_event *event, uint32_t ipv4)
{
    struct in_addr address = {.s_addr = ipv4};
    char text[INET_ADDRSTRLEN];
    if (!inet_ntop(AF_INET, &address, text, sizeof text)) return 0;
    int n = snprintf(event->address, sizeof event->address, "%s:%d", text, PAIR_PORT);
    return n > 0 && (size_t)n < sizeof event->address;
}

static int nonblocking(int fd)
{
    int flags = fcntl(fd, F_GETFL, 0);
    return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

static int listener(void)
{
    int fd = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (fd < 0) return -1;
    int one = 1;
    (void)setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_ANY);
    addr.sin_port = htons(PAIR_PORT);
    int result = bind(fd, (struct sockaddr *)&addr, sizeof addr);
    if (result || listen(fd, 1) || !nonblocking(fd)) {
        close(fd);
        return -1;
    }
    return fd;
}

static int allowed_peer(const struct sockaddr_storage *addr)
{
    if (addr->ss_family == AF_INET) {
        const struct sockaddr_in *v4 = (const struct sockaddr_in *)addr;
        return lan_ipv4((const uint8_t *)&v4->sin_addr);
    }
    return 0;
}

static int socket_recv(void *ctx, uint8_t *buf, size_t length)
{
    service_state *s = ctx;
    ssize_t n = recv(s->fd, buf, length, 0);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_IO_WANT;
    }
    return n < 0 ? NOVA_IO_ERROR : (int)n;
}

static int socket_send(void *ctx, const uint8_t *buf, size_t length)
{
    service_state *s = ctx;
    ssize_t n = send(s->fd, buf, length, 0);
    if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
        return NOVA_IO_WANT;
    }
    return n < 0 ? NOVA_IO_ERROR : (int)n;
}

static int64_t wall_time(void *ctx)
{
    (void)ctx;
    return (int64_t)time(NULL);
}

static uint64_t ticks_ms(void *ctx)
{
    (void)ctx;
    return (uint64_t)esp_timer_get_time() / 1000;
}

static int wait_socket(void *ctx, int writing, uint32_t milliseconds)
{
    service_state *s = ctx;
    if (!online(s->version)) return -1;
    if (milliseconds > 200) milliseconds = 200;
    struct timeval tv = {.tv_sec = 0, .tv_usec = milliseconds * 1000};
    fd_set read_set;
    fd_set write_set;
    FD_ZERO(&read_set);
    FD_ZERO(&write_set);
    if (writing) FD_SET(s->fd, &write_set);
    else FD_SET(s->fd, &read_set);
    int ret = select(s->fd + 1, &read_set, &write_set, NULL, &tv);
    if (!online(s->version)) return -1;
    return ret < 0 && errno != EINTR ? -1 : 0;
}

static int store_bundle(void *ctx, const nova_bundle *bundle)
{
    service_state *s = ctx;
    if (!online(s->version) || !bundle || !bundle->node_id || !bundle->core_addrs ||
        bundle->core_addrs_count == 0 || bundle->core_addrs_count > BOUND_MAX_ADDRS) return -1;
    bound_record record = {0};
    record.node.data = (const uint8_t *)bundle->node_id;
    record.node.length = strnlen(bundle->node_id, BOUND_MAX_TEXT + 1);
    record.count = bundle->core_addrs_count;
    for (size_t i = 0; i < record.count; i++) {
        if (!bundle->core_addrs[i]) return -1;
        record.addresses[i].data = (const uint8_t *)bundle->core_addrs[i];
        record.addresses[i].length = strnlen(bundle->core_addrs[i], BOUND_MAX_TEXT + 1);
    }
    record.ca = (bound_slice){bundle->ca_cert, bundle->ca_cert_len};
    record.certificate = (bound_slice){bundle->client_cert, bundle->client_cert_len};
    s->bound_len = bound_record_encode(s->bound_data, BOUND_CAPACITY, &record);
    if (!s->bound_len || !parse_bound(s) || !online(s->version)) return -1;
    if (identity_store_erase(IDENTITY_PENDING) != IDENTITY_OK ||
        identity_store_erase(IDENTITY_TRUST) != IDENTITY_OK) return -1;
    if (identity_store_create(RECORD_BOUND, s->bound_data, s->bound_len) != IDENTITY_OK) return -1;
    s->committed = 1;
    return 0;
}

static pair_outcome serve(service_state *s, int fd, int bound)
{
    s->fd = fd;
    s->committed = 0;
    nova_pair_io io = {socket_recv, socket_send, wall_time, ticks_ms, wait_socket, store_bundle, s};
    nova_pairing_config config = {s->event.name, "esp32", "nova", s->key, s->key_len, &s->rng};
    if (!bound) publish(s, PAIR_EVENT_ACTIVE, PAIR_ERROR_NONE);
    int result = bound ? nova_pair_serve_bound(&config, s->ca_fingerprint,
                                              s->cert_fingerprint, &io) :
                         nova_pair_serve(&config, &io);
    ESP_LOGI("pair", "serve result=%d", result);
    high_water();
    if (bound) return pair_policy_result(result, 1);
    if (s->committed) return PAIR_OUT_PAIRED;
    return pair_policy_result(result, 0);
}

static int accept_ready(int fd, uint32_t version)
{
    struct timeval tv = {.tv_sec = 0, .tv_usec = 200000};
    fd_set set;
    FD_ZERO(&set);
    FD_SET(fd, &set);
    int ret = select(fd + 1, &set, NULL, NULL, &tv);
    return online(version) && ret > 0 && FD_ISSET(fd, &set);
}

static int open_peer(int fd)
{
    struct sockaddr_storage address;
    socklen_t length = sizeof address;
    int peer = accept(fd, (struct sockaddr *)&address, &length);
    if (peer < 0) return -1;
    if (!allowed_peer(&address) || !nonblocking(peer)) {
        close(peer);
        return -1;
    }
    return peer;
}

static pair_event_error listen_loop(service_state *s, int *bound_in_boot, int bound)
{
    int fd4 = listener();
    if (fd4 < 0) return PAIR_ERROR_NETWORK;
    s->event.paired_in_boot = *bound_in_boot;
    if (bound) publish(s, PAIR_EVENT_BOUND, PAIR_ERROR_NONE);
    else {
        ESP_LOGI("pair", "ready name=%s fingerprint=%s", s->event.name, s->event.fingerprint);
        publish(s, PAIR_EVENT_READY, PAIR_ERROR_NONE);
    }
    pair_event_error error = PAIR_ERROR_NONE;
    while (online(s->version)) {
        int ready = accept_ready(fd4, s->version) ? fd4 : -1;
        if (ready < 0) continue;
        int peer = open_peer(ready);
        if (peer < 0) continue;
        crypto_lock();
        /* Unlinking stops the network first and then takes this lock. */
        if (!online(s->version)) {
            crypto_unlock();
            close(peer);
            break;
        }
        if (bound && crypto_session_active()) {
            crypto_unlock();
            close(peer);
            continue;
        }
        pair_outcome outcome = serve(s, peer, bound);
        crypto_unlock();
        close(peer);
        s->fd = -1;
        if (outcome == PAIR_OUT_PAIRED) {
            bound = 1;
            *bound_in_boot = 1;
            s->event.paired_in_boot = 1;
            publish(s, PAIR_EVENT_BOUND, PAIR_ERROR_NONE);
        } else if (outcome == PAIR_OUT_STORAGE || outcome == PAIR_OUT_RESOURCE) {
            error = outcome == PAIR_OUT_STORAGE ? PAIR_ERROR_STORAGE : PAIR_ERROR_RESOURCE;
            break;
        } else if (!bound && online(s->version)) {
            publish(s, PAIR_EVENT_READY, PAIR_ERROR_NONE);
        }
    }
    close(fd4);
    return error;
}

static void release_state(service_state *s)
{
    if (s->rng_ready) wc_FreeRng(&s->rng);
    if (s->key) {
        wipe(s->key, NOVA_IDENTITY_KEY_DER_MAX);
        free(s->key);
    }
    if (s->bound_data) {
        wipe(s->bound_data, BOUND_CAPACITY);
        free(s->bound_data);
    }
    wipe(s, sizeof *s);
}

static pair_event_error run_online(uint32_t version, uint32_t ip, int *bound_in_boot)
{
    service_state s = {0};
    s.version = version;
    s.fd = -1;
    if (!set_address(&s.event, ip)) return PAIR_ERROR_RESOURCE;
    publish(&s, PAIR_EVENT_PREPARING, PAIR_ERROR_NONE);
    board_clock_start();
    while (online(version) && !board_clock_valid()) vTaskDelay(pdMS_TO_TICKS(100));
    if (!online(version)) return PAIR_ERROR_NONE;
    s.key = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    s.bound_data = heap_caps_malloc(BOUND_CAPACITY, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    pair_event_error error = PAIR_ERROR_RESOURCE;
    if (!s.key || !s.bound_data) goto done;
    crypto_lock();
    /* Unlinking stops the network first and then takes this lock. */
    if (!online(version)) {
        crypto_unlock();
        error = PAIR_ERROR_NONE;
        goto done;
    }
    if (wc_InitRng(&s.rng) != 0) {
        crypto_unlock();
        goto done;
    }
    s.rng_ready = 1;
    int bound = 0;
    error = PAIR_ERROR_STORAGE;
    int loaded = load_records(&s, &bound);
    crypto_unlock();
    if (!loaded) goto done;
    error = PAIR_ERROR_RESOURCE;
    if (!make_name(&s.event)) goto done;
    if (!online(version)) {
        error = PAIR_ERROR_NONE;
        goto done;
    }
    if (bound && !*bound_in_boot) {
        publish(&s, PAIR_EVENT_BOUND, PAIR_ERROR_NONE);
        while (online(version)) vTaskDelay(pdMS_TO_TICKS(100));
        error = PAIR_ERROR_NONE;
    } else {
        error = listen_loop(&s, bound_in_boot, bound);
    }
done:
    if (error != PAIR_ERROR_NONE && online(version)) publish(&s, PAIR_EVENT_ERROR, error);
    crypto_lock();
    release_state(&s);
    crypto_unlock();
    return error;
}

static void service_task(void *arg)
{
    (void)arg;
    int bound_in_boot = 0;
    uint32_t handled = 0;
    uint32_t last_retry = 0;
    for (;;) {
        uint32_t version;
        uint32_t ip;
        network_snapshot(&version, &ip);
        uint32_t retry = (uint32_t)atomic_load(&retry_version);
        if (ip && (version != handled || retry != last_retry)) {
            handled = version;
            last_retry = retry;
            (void)run_online(version, ip, &bound_in_boot);
        }
        ulTaskNotifyTake(pdTRUE, pdMS_TO_TICKS(200));
    }
}

esp_err_t pair_service_init(void)
{
    events = xQueueCreate(12, sizeof(pair_event));
    if (!events) return ESP_ERR_NO_MEM;
    if (xTaskCreateWithCaps(service_task, "pair", 16384, NULL, 5, &task,
                            MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT) != pdPASS) {
        return ESP_ERR_NO_MEM;
    }
    return ESP_OK;
}

uint32_t pair_service_network(int up, uint32_t ipv4)
{
    portENTER_CRITICAL(&network_lock);
    network_ip = up ? ipv4 : 0;
    network_version++;
    uint32_t version = network_version;
    portEXIT_CRITICAL(&network_lock);
    xTaskNotifyGive(task);
    return version;
}

void pair_service_retry(void)
{
    atomic_fetch_add(&retry_version, 1);
    xTaskNotifyGive(task);
}

int pair_service_poll(pair_event *event)
{
    return xQueueReceive(events, event, 0) == pdTRUE;
}
