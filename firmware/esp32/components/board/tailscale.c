#include "tailscale.h"
#include <stdatomic.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
static atomic_int path_state = ATOMIC_VAR_INIT(-1);
void tailscale_path(int tunnel) { atomic_store(&path_state, tunnel); }
int tailscale_using_tunnel(void) { return atomic_load(&path_state) == 1; }
#if NOVA_TAILSCALE
#include "microlink.h"
static atomic_int started;
static _Atomic(microlink_t *) active;
static void silence_logs(void)
{
    static const char *const tags[] = {"wg", "ml_at_sock", "ml_coord_tls", "ml_config", "ml_peer_nvs", "ml_udp", "ml_zc", "ml_cell", "ml_wg_mgr", "ml_derp", "ml_h2", "ml_stun", "ml_coord", "ml_net_io", "microlink", "ml_net_sw", "ml_tcp", "ml_ota", "ml_noise", "ml_filter"};
    for (size_t i = 0; i < sizeof(tags) / sizeof(tags[0]); ++i) esp_log_level_set(tags[i], ESP_LOG_NONE);
}
static void start_tunnel(void *arg)
{
    (void)arg;
    const microlink_config_t config = {.auth_key = NULL, .device_name = "nova-terminal", .disco_heartbeat_ms = 10000, .stun_interval_ms = 60000};
    silence_logs();
    microlink_t *ml = microlink_init(&config);
    if (ml) {
        esp_err_t err = microlink_start(ml);
        silence_logs();
        if (err == ESP_OK) atomic_store(&active, ml);
        else { microlink_destroy(ml); atomic_store(&started, 0); ESP_LOGE("tunnel", "start failed"); }
    } else { atomic_store(&started, 0); ESP_LOGE("tunnel", "init failed"); }
    vTaskDelete(NULL);
}
#endif
void *tailscale_handle(void)
{
#if NOVA_TAILSCALE
    return atomic_load(&active);
#else
    return NULL;
#endif
}
void tailscale_get(tailscale_status *out)
{
    if (!out) return;
    memset(out, 0, sizeof(*out));
#if NOVA_TAILSCALE
    out->state = SETTINGS_TAILSCALE_OFF;
    microlink_t *ml = atomic_load(&active);
    if (!ml) return;
    static microlink_snapshot_t snapshot;
    microlink_get_snapshot(ml, &snapshot);
    switch (snapshot.state) {
    case ML_STATE_NEEDS_LOGIN: out->state = SETTINGS_TAILSCALE_LOGIN; (void)microlink_get_auth_url(ml, out->login_url, sizeof(out->login_url)); break;
    case ML_STATE_CONNECTING: case ML_STATE_REGISTERING: case ML_STATE_RECONNECTING: out->state = SETTINGS_TAILSCALE_CONNECTING; break;
    case ML_STATE_CONNECTED: out->state = SETTINGS_TAILSCALE_CONNECTED; break;
    default: break;
    }
    if (snapshot.vpn_ip) microlink_ip_to_str(snapshot.vpn_ip, out->ip);
    memcpy(out->name, snapshot.self_name, sizeof(out->name) - 1);
#else
    out->state = SETTINGS_TAILSCALE_UNAVAILABLE;
#endif
}
void tailscale_network_up(void)
{
#if NOVA_TAILSCALE
    int expected = 0;
    if (atomic_compare_exchange_strong(&started, &expected, 1) && xTaskCreate(start_tunnel, "tunnel_init", 8192, NULL, 2, NULL) != pdPASS) {
        atomic_store(&started, 0); ESP_LOGE("tunnel", "cannot start task");
    }
#endif
}
void tailscale_log(const char *event)
{
    unsigned internal = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    ESP_LOGI("tunnel", "event=%s internal_free=%u internal_min=%u internal_largest=%u psram_free=%u path=%s", event,
        (unsigned)heap_caps_get_free_size(internal), (unsigned)heap_caps_get_minimum_free_size(internal),
        (unsigned)heap_caps_get_largest_free_block(internal), (unsigned)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT),
        atomic_load(&path_state) < 0 ? "none" : tailscale_using_tunnel() ? "tunnel" : "lan");
}
