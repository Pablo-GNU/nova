#include "tailscale.h"
#include <stdatomic.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "esp_attr.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
static atomic_int path_state = ATOMIC_VAR_INIT(-1);
void tailscale_path(int tunnel) { atomic_store(&path_state, tunnel); }
int tailscale_using_tunnel(void) { return atomic_load(&path_state) == 1; }
#if NOVA_TAILSCALE
#if !CONFIG_ML_CTRL_TLS_VERIFY_CERT || !CONFIG_ML_DERP_VERIFY_CERT || !CONFIG_ML_CTRL_TLS
#error "MicroLink control TLS and certificate verification are required"
#endif
#include "microlink.h"
#include "nvs.h"
#include "nvs_flash.h"
static atomic_int started;
static atomic_int network_up;
static int64_t next_task_attempt;
static portMUX_TYPE handle_lock = portMUX_INITIALIZER_UNLOCKED;
static microlink_t *active;
static unsigned users;
static int resetting;
static int initializing;
static atomic_int linked_cache;
static atomic_int needs_restart;
/* 0 = unread, 1 = loading, 2 = loaded */
static atomic_int linked_loaded;
static void load_linked(void)
{
    int expected = 0;
    if (atomic_compare_exchange_strong(&linked_loaded, &expected, 1)) {
        nvs_handle_t nvs;
        uint8_t value = 0;
        if (nvs_open("tunnel", NVS_READONLY, &nvs) == ESP_OK) {
            (void)nvs_get_u8(nvs, "linked", &value);
            nvs_close(nvs);
        }
        atomic_store(&linked_cache, value == 1);
        atomic_store(&linked_loaded, 2);
    } else {
        while (atomic_load(&linked_loaded) != 2) vTaskDelay(pdMS_TO_TICKS(10));
    }
}
static void remember_linked(void)
{
    load_linked();
    if (atomic_load(&linked_cache)) return;
    nvs_handle_t nvs;
    if (nvs_open("tunnel", NVS_READWRITE, &nvs) != ESP_OK) return;
    esp_err_t err = nvs_set_u8(nvs, "linked", 1);
    if (err == ESP_OK) err = nvs_commit(nvs);
    nvs_close(nvs);
    if (err == ESP_OK) atomic_store(&linked_cache, 1);
}
static void silence_logs(void)
{
    static const char *const tags[] = {"wg", "ml_at_sock", "ml_coord_tls", "ml_config", "ml_peer_nvs", "ml_udp", "ml_zc", "ml_cell", "ml_wg_mgr", "ml_derp", "ml_h2", "ml_stun", "ml_coord", "ml_net_io", "microlink", "ml_net_sw", "ml_tcp", "ml_ota", "ml_noise", "ml_filter"};
    for (size_t i = 0; i < sizeof(tags) / sizeof(tags[0]); ++i) esp_log_level_set(tags[i], ESP_LOG_NONE);
}
static void log_failure(const char *step, esp_err_t err)
{
    unsigned caps = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    ESP_LOGE("tunnel", "%s failed: %s internal_free=%u internal_largest=%u", step,
             esp_err_to_name(err), (unsigned)heap_caps_get_free_size(caps),
             (unsigned)heap_caps_get_largest_free_block(caps));
}
static void start_tunnel(void *arg)
{
    (void)arg;
    const microlink_config_t config = {.auth_key = NULL, .device_name = "nova-terminal", .disco_heartbeat_ms = 10000, .stun_interval_ms = 60000};
    static const unsigned backoff[] = {5, 10, 20, 40, 60};
    unsigned attempt = 0;
    for (;;) {
        int begin = 0;
        portENTER_CRITICAL(&handle_lock);
        if (atomic_load(&network_up) && !resetting) { initializing = 1; begin = 1; }
        portEXIT_CRITICAL(&handle_lock);
        if (!begin) { vTaskDelay(pdMS_TO_TICKS(250)); continue; }
        silence_logs();
        microlink_t *ml = microlink_init(&config);
        if (!ml) {
            log_failure("init", ESP_FAIL);
        } else {
            esp_err_t err = microlink_start(ml);
            silence_logs();
            if (err == ESP_OK) {
                portENTER_CRITICAL(&handle_lock);
                active = ml;
                initializing = 0;
                portEXIT_CRITICAL(&handle_lock);
                vTaskDelete(NULL);
                return;
            }
            log_failure("start", err);
            while ((err = microlink_stop(ml)) != ESP_OK) {
                log_failure("stop", err);
                vTaskDelay(pdMS_TO_TICKS(1000));
            }
            microlink_destroy(ml);
        }
        portENTER_CRITICAL(&handle_lock);
        initializing = 0;
        portEXIT_CRITICAL(&handle_lock);
        unsigned wait = backoff[attempt < 5 ? attempt : 4];
        if (attempt < 4) ++attempt;
        for (unsigned i = 0; i < wait * 4; ++i) vTaskDelay(pdMS_TO_TICKS(250));
    }
}
#endif
void *tailscale_acquire(void)
{
#if NOVA_TAILSCALE
    portENTER_CRITICAL(&handle_lock);
    microlink_t *ml = resetting || atomic_load(&needs_restart) ? NULL : active;
    if (ml) ++users;
    portEXIT_CRITICAL(&handle_lock);
    return ml;
#else
    return NULL;
#endif
}
void tailscale_release(void)
{
#if NOVA_TAILSCALE
    portENTER_CRITICAL(&handle_lock);
    if (users) --users;
    portEXIT_CRITICAL(&handle_lock);
#endif
}
int tailscale_needs_restart(void)
{
#if NOVA_TAILSCALE
    return atomic_load(&needs_restart);
#else
    return 0;
#endif
}
int tailscale_linked(void)
{
#if NOVA_TAILSCALE
    load_linked();
    return atomic_load(&linked_cache);
#else
    return 0;
#endif
}
#if NOVA_TAILSCALE
static int erase_namespace(const char *name)
{
    nvs_handle_t nvs;
    esp_err_t err = nvs_open(name, NVS_READWRITE, &nvs);
    if (err != ESP_OK) return 0;
    err = nvs_erase_all(nvs);
    if (err == ESP_OK) err = nvs_commit(nvs);
    nvs_close(nvs);
    if (err != ESP_OK) return 0;
    nvs_iterator_t it = NULL;
    err = nvs_entry_find(NVS_DEFAULT_PART_NAME, name, NVS_TYPE_ANY, &it);
    if (it) nvs_release_iterator(it);
    return err == ESP_ERR_NVS_NOT_FOUND;
}
#endif
int tailscale_reset(void)
{
#if NOVA_TAILSCALE
    load_linked();
    portENTER_CRITICAL(&handle_lock);
    if (resetting) { portEXIT_CRITICAL(&handle_lock); return 0; }
    resetting = 1;
    portEXIT_CRITICAL(&handle_lock);
    int64_t deadline = esp_timer_get_time() + 10000000;
    for (;;) {
        portENTER_CRITICAL(&handle_lock);
        int busy = users != 0 || initializing;
        portEXIT_CRITICAL(&handle_lock);
        if (!busy) break;
        if (esp_timer_get_time() >= deadline) goto fail;
        vTaskDelay(pdMS_TO_TICKS(20));
    }
    deadline = esp_timer_get_time() + 10000000;
    while (atomic_load(&path_state) != -1) {
        if (esp_timer_get_time() >= deadline) goto fail;
        vTaskDelay(pdMS_TO_TICKS(20));
    }
    portENTER_CRITICAL(&handle_lock);
    microlink_t *ml = active;
    portEXIT_CRITICAL(&handle_lock);
    if (ml) {
        /* The configured MicroLink stop timeout is 30 s; never destroy on failure. */
        if (microlink_stop(ml) != ESP_OK) {
            atomic_store(&needs_restart, 1);
            goto fail;
        }
        atomic_store(&needs_restart, 0);
        portENTER_CRITICAL(&handle_lock);
        active = NULL;
        portEXIT_CRITICAL(&handle_lock);
        microlink_destroy(ml);
    }
    int ok = 1;
    static const char *const names[] = {"microlink", "ml_peers", "ml_wg", "ml_config", "tunnel"};
    for (size_t i = 0; i < sizeof(names) / sizeof(names[0]); ++i) ok &= erase_namespace(names[i]);
    /* Reload on the next query, including when erasure only partly succeeded. */
    atomic_store(&linked_loaded, 0);
    portENTER_CRITICAL(&handle_lock);
    resetting = 0;
    portEXIT_CRITICAL(&handle_lock);
    if (ml) atomic_store(&started, 0);
    if (atomic_load(&network_up)) tailscale_network_up();
    return ok;
fail:
    portENTER_CRITICAL(&handle_lock);
    resetting = 0;
    portEXIT_CRITICAL(&handle_lock);
    return 0;
#else
    return 0;
#endif
}
void tailscale_get(tailscale_status *out)
{
    if (!out) return;
    memset(out, 0, sizeof(*out));
#if NOVA_TAILSCALE
    out->state = atomic_load(&network_up) ? SETTINGS_TAILSCALE_CONNECTING : SETTINGS_TAILSCALE_OFF;
    microlink_t *ml = tailscale_acquire();
    if (!ml) return;
    static EXT_RAM_BSS_ATTR microlink_snapshot_t snapshot;
    microlink_get_snapshot(ml, &snapshot);
    switch (snapshot.state) {
    case ML_STATE_AUTH_FAILED: case ML_STATE_NEEDS_LOGIN: out->state = SETTINGS_TAILSCALE_LOGIN; (void)microlink_get_auth_url(ml, out->login_url, sizeof(out->login_url)); break;
    case ML_STATE_CONNECTING: case ML_STATE_REGISTERING: case ML_STATE_RECONNECTING: out->state = SETTINGS_TAILSCALE_CONNECTING; break;
    case ML_STATE_CONNECTED: out->state = SETTINGS_TAILSCALE_CONNECTED; remember_linked(); break;
    default: break;
    }
    if (snapshot.vpn_ip) microlink_ip_to_str(snapshot.vpn_ip, out->ip);
    memcpy(out->name, snapshot.self_name, sizeof(out->name) - 1);
    tailscale_release();
#else
    out->state = SETTINGS_TAILSCALE_UNAVAILABLE;
#endif
}
void tailscale_network_up(void)
{
#if NOVA_TAILSCALE
    atomic_store(&network_up, 1);
    int64_t now = esp_timer_get_time();
    int expected = 0;
    if (now >= next_task_attempt && atomic_compare_exchange_strong(&started, &expected, 1) &&
        xTaskCreate(start_tunnel, "tunnel_init", 8192, NULL, 2, NULL) != pdPASS) {
        atomic_store(&started, 0);
        next_task_attempt = now + 5000000;
        log_failure("task", ESP_ERR_NO_MEM);
    }
#endif
}
void tailscale_network_down(void)
{
#if NOVA_TAILSCALE
    atomic_store(&network_up, 0);
#endif
}
void tailscale_log(const char *event)
{
#if NOVA_TAILSCALE
    microlink_t *ml = tailscale_acquire();
    if (ml) {
        if (microlink_is_connected(ml)) remember_linked();
        tailscale_release();
    }
#endif
    unsigned internal = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    ESP_LOGI("tunnel", "event=%s internal_free=%u internal_min=%u internal_largest=%u psram_free=%u path=%s", event,
        (unsigned)heap_caps_get_free_size(internal), (unsigned)heap_caps_get_minimum_free_size(internal),
        (unsigned)heap_caps_get_largest_free_block(internal), (unsigned)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT),
        atomic_load(&path_state) < 0 ? "none" : tailscale_using_tunnel() ? "tunnel" : "lan");
}
