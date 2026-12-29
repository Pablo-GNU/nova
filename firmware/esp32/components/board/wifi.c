#include "wifi.h"
#include "power_board.h"
#include <stdlib.h>
#include <string.h>
#include "esp_event.h"
#include "esp_log.h"
#include "esp_netif.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/task.h"

#define SCAN_LIMIT 40
#define US_SECOND 1000000LL

typedef enum { CMD_SCAN, CMD_CONNECT, CMD_STOP, EVT_SCAN, EVT_UP, EVT_DOWN, EVT_IP, EVT_LOST }
    message_kind;
typedef struct {
    message_kind kind;
    uint32_t generation;
    int reason;
    uint32_t ipv4;
    int64_t limit;
    uint8_t bssid[6];
    wifi_credentials *credentials;
} message;
typedef enum { RADIO_IDLE, RADIO_DISCONNECTING, RADIO_SCANNING, RADIO_CONNECTING,
               RADIO_ADDRESS, RADIO_CONNECTED } radio_state;

static QueueHandle_t commands;
static QueueHandle_t events;
static esp_netif_t *station;
static portMUX_TYPE scan_lock = portMUX_INITIALIZER_UNLOCKED;
static wifi_ap scan_results[SCAN_LIMIT];
static size_t scan_count;
static wifi_ap_record_t records[SCAN_LIMIT];
static radio_state state;
static int associated;
static int scanning_online;
static int verifying_open;
static message verification;
static uint8_t probe_name[33];
static message pending;
static int has_pending;
static uint32_t active_generation;
static uint32_t scan_generation;
static int64_t deadline;
static int retries;
static int expect_open;
static wifi_error last_error;
static int has_error;

static void wipe(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static void discard(message *m)
{
    if (m->credentials) {
        wipe(m->credentials, sizeof *m->credentials);
        free(m->credentials);
    }
    wipe(m, sizeof *m);
}

static void emit(net_event_kind kind, uint32_t generation, wifi_error error)
{
    net_event event = {.kind = kind, .generation = generation, .error = error};
    if (xQueueSend(events, &event, 0) != pdTRUE) {
        ESP_LOGE("net", "Event queue full");
    }
}

static void post(message *m)
{
    if (xQueueSend(commands, m, 0) != pdTRUE) {
        if (m->kind == CMD_CONNECT) emit(NET_EVENT_FAILED, m->generation, WIFI_TIMEOUT);
        if (m->kind == CMD_SCAN) {
            portENTER_CRITICAL(&scan_lock);
            scan_count = 0;
            portEXIT_CRITICAL(&scan_lock);
            emit(NET_EVENT_SCAN, m->generation, WIFI_TIMEOUT);
        }
        discard(m);
        return;
    }
    wipe(m, sizeof *m);
}

static void event_handler(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    (void)arg;
    message m = {0};
    if (base == WIFI_EVENT && id == WIFI_EVENT_SCAN_DONE) {
        m.kind = EVT_SCAN;
        m.reason = ((wifi_event_sta_scan_done_t *)data)->status;
    }
    else if (base == WIFI_EVENT && id == WIFI_EVENT_STA_CONNECTED) m.kind = EVT_UP;
    else if (base == WIFI_EVENT && id == WIFI_EVENT_STA_DISCONNECTED) {
        m.kind = EVT_DOWN;
        m.reason = ((wifi_event_sta_disconnected_t *)data)->reason;
    } else if (base == IP_EVENT && id == IP_EVENT_STA_GOT_IP) {
        m.kind = EVT_IP;
        m.ipv4 = ((ip_event_got_ip_t *)data)->ip_info.ip.addr;
    }
    else if (base == IP_EVENT && id == IP_EVENT_STA_LOST_IP) m.kind = EVT_LOST;
    else return;
    post(&m);
}

static void collect_scan(void)
{
    uint16_t count = SCAN_LIMIT;
    wifi_ap mapped[SCAN_LIMIT];
    size_t n = 0;
    if (esp_wifi_scan_get_ap_records(&count, records) != ESP_OK) count = 0;
    for (size_t i = 0; i < count; i++) {
        size_t length = strnlen((const char *)records[i].ssid, 32);
        if (!length) continue;
        size_t j = 0;
        for (; j < n; j++) {
            if (mapped[j].ssid_len == length &&
                !memcmp(mapped[j].ssid, records[i].ssid, length)) break;
        }
        if (j < n && mapped[j].rssi >= records[i].rssi) continue;
        if (j == n) n++;
        memset(&mapped[j], 0, sizeof mapped[j]);
        memcpy(mapped[j].ssid, records[i].ssid, length);
        mapped[j].ssid_len = length;
        mapped[j].rssi = records[i].rssi;
        mapped[j].security = wifi_auth_security(records[i].authmode);
    }
    portENTER_CRITICAL(&scan_lock);
    memcpy(scan_results, mapped, n * sizeof *mapped);
    scan_count = n;
    portEXIT_CRITICAL(&scan_lock);
    ESP_LOGI("net", "Scan complete: %u records", (unsigned)n);
}

static void start_pending(void);

static void begin_disconnect(void)
{
    state = RADIO_DISCONNECTING;
    deadline = esp_timer_get_time() + US_SECOND;
    (void)esp_wifi_disconnect();
}

static void start_pending(void)
{
    if (!has_pending) return;
    message m = pending;
    memset(&pending, 0, sizeof pending);
    has_pending = 0;
    if (m.kind == CMD_STOP) {
        state = m.reason && associated ? RADIO_CONNECTED : RADIO_IDLE;
        discard(&m);
        return;
    }
    if (m.kind == CMD_SCAN) {
        wifi_scan_config_t config = {0};
        config.show_hidden = true;
        scanning_online = associated;
        scan_generation = m.generation;
        portENTER_CRITICAL(&scan_lock);
        scan_count = 0;
        portEXIT_CRITICAL(&scan_lock);
        state = RADIO_SCANNING;
        deadline = esp_timer_get_time() + 20 * US_SECOND;
        if (esp_wifi_scan_start(&config, false) != ESP_OK) {
            state = associated ? RADIO_CONNECTED : RADIO_IDLE;
            emit(NET_EVENT_SCAN, scan_generation, WIFI_TIMEOUT);
        }
        discard(&m);
        return;
    }
    if (!m.credentials->password[0] && !m.reason) {
        memset(probe_name, 0, sizeof probe_name);
        memcpy(probe_name, m.credentials->ssid, m.credentials->ssid_len);
        wifi_scan_config_t probe = {0};
        probe.ssid = probe_name;
        probe.show_hidden = true;
        verification = m;
        memset(&m, 0, sizeof m);
        verifying_open = 1;
        scanning_online = 0;
        state = RADIO_SCANNING;
        deadline = verification.limit;
        if (esp_wifi_scan_start(&probe, false) != ESP_OK) {
            emit(NET_EVENT_FAILED, verification.generation, WIFI_TIMEOUT);
            discard(&verification);
            verifying_open = 0;
            state = RADIO_IDLE;
        }
        return;
    }
    wifi_config_t config = {0};
    memcpy(config.sta.ssid, m.credentials->ssid, m.credentials->ssid_len);
    if (m.reason) {
        config.sta.bssid_set = true;
        memcpy(config.sta.bssid, m.bssid, sizeof config.sta.bssid);
    }
    memcpy(config.sta.password, m.credentials->password, sizeof config.sta.password);
    config.sta.scan_method = WIFI_ALL_CHANNEL_SCAN;
    config.sta.sort_method = WIFI_CONNECT_AP_BY_SIGNAL;
    expect_open = !m.credentials->password[0];
    config.sta.threshold.authmode = expect_open ? WIFI_AUTH_OPEN : WIFI_AUTH_WPA2_PSK;
    config.sta.pmf_cfg.capable = true;
    config.sta.sae_pwe_h2e = WPA3_SAE_PWE_BOTH;
    active_generation = m.generation;
    int64_t attempt_limit = m.limit;
    retries = 0;
    has_error = 0;
    (void)esp_netif_dhcpc_stop(station);
    (void)esp_netif_dhcpc_start(station);
    esp_err_t error = esp_wifi_set_config(WIFI_IF_STA, &config);
    wipe(&config, sizeof config);
    discard(&m);
    if (error == ESP_OK) error = esp_wifi_connect();
    if (error != ESP_OK) {
        state = RADIO_IDLE;
        emit(NET_EVENT_FAILED, active_generation, WIFI_TIMEOUT);
        return;
    }
    state = RADIO_CONNECTING;
    deadline = attempt_limit;
    ESP_LOGI("net", "Connecting");
}

static void handle_command(message *m)
{
    if (m->kind == CMD_CONNECT) m->limit = esp_timer_get_time() + 20 * US_SECOND;
    if (has_pending) discard(&pending);
    pending = *m;
    memset(m, 0, sizeof *m);
    has_pending = 1;
    if (state == RADIO_SCANNING) {
        (void)esp_wifi_scan_stop();
        deadline = esp_timer_get_time() + US_SECOND;
        return;
    }
    if (state == RADIO_DISCONNECTING) return;
    if (state == RADIO_CONNECTED && pending.kind == CMD_SCAN) {
        start_pending();
        return;
    }
    if (state == RADIO_CONNECTED || state == RADIO_CONNECTING || state == RADIO_ADDRESS) {
        begin_disconnect();
        return;
    }
    start_pending();
}

static void fail_attempt(wifi_error error)
{
    state = RADIO_IDLE;
    associated = 0;
    emit(NET_EVENT_FAILED, active_generation, error);
}

static void handle_event(message *m)
{
    if (m->kind == EVT_SCAN && state == RADIO_SCANNING) {
        if (verifying_open) {
            verifying_open = 0;
            if (has_pending) {
                discard(&verification);
                state = RADIO_IDLE;
                start_pending();
                return;
            }
            uint16_t count = SCAN_LIMIT;
            int best = -1;
            if (esp_wifi_scan_get_ap_records(&count, records) != ESP_OK) count = 0;
            for (int i = 0; i < count; i++) {
                size_t len = strnlen((const char *)records[i].ssid, 32);
                if (len != verification.credentials->ssid_len ||
                    memcmp(records[i].ssid, verification.credentials->ssid, len) ||
                    records[i].authmode != WIFI_AUTH_OPEN) continue;
                if (best < 0 || records[i].rssi > records[best].rssi) best = i;
            }
            if (best < 0) {
                emit(NET_EVENT_FAILED, verification.generation, WIFI_NOT_FOUND);
                discard(&verification);
                state = RADIO_IDLE;
                return;
            }
            verification.reason = 1;
            memcpy(verification.bssid, records[best].bssid, sizeof verification.bssid);
            pending = verification;
            memset(&verification, 0, sizeof verification);
            has_pending = 1;
            state = RADIO_IDLE;
            start_pending();
        } else if (has_pending) {
            state = scanning_online ? RADIO_CONNECTED : RADIO_IDLE;
            if (associated && pending.kind != CMD_SCAN && !pending.reason) begin_disconnect();
            else start_pending();
        } else {
            if (!m->reason) collect_scan();
            else {
                portENTER_CRITICAL(&scan_lock);
                scan_count = 0;
                portEXIT_CRITICAL(&scan_lock);
            }
            state = scanning_online && associated ? RADIO_CONNECTED : RADIO_IDLE;
            emit(NET_EVENT_SCAN, scan_generation, WIFI_TIMEOUT);
        }
    } else if (m->kind == EVT_DOWN) {
        if (wifi_disconnect_is_stale(m->reason, state == RADIO_CONNECTING)) return;
        ESP_LOGI("net", "Disconnected reason=%d", m->reason);
        associated = 0;
        if (state == RADIO_DISCONNECTING) {
            state = RADIO_IDLE;
            start_pending();
        } else if (state == RADIO_CONNECTING || state == RADIO_ADDRESS) {
            last_error = wifi_disconnect_error(m->reason);
            has_error = 1;
            if (!retries++ && esp_timer_get_time() < deadline && esp_wifi_connect() == ESP_OK) {
                state = RADIO_CONNECTING;
            } else {
                fail_attempt(last_error);
            }
        } else if (state == RADIO_CONNECTED || (state == RADIO_SCANNING && scanning_online)) {
            if (state == RADIO_SCANNING) scanning_online = 0;
            else state = RADIO_IDLE;
            emit(NET_EVENT_FAILED, active_generation, wifi_disconnect_error(m->reason));
        }
    } else if (m->kind == EVT_UP && state == RADIO_CONNECTING) {
        associated = 1;
        wifi_ap_record_t info = {0};
        esp_err_t error = esp_wifi_sta_get_ap_info(&info);
        if (expect_open && (error != ESP_OK || info.authmode != WIFI_AUTH_OPEN)) {
            emit(NET_EVENT_FAILED, active_generation, WIFI_NOT_FOUND);
            begin_disconnect();
            return;
        }
        state = RADIO_ADDRESS;
        deadline = esp_timer_get_time() + 15 * US_SECOND;
        if (error == ESP_OK) {
            ESP_LOGI("net", "Associated RSSI=%d", info.rssi);
        } else {
            ESP_LOGI("net", "Associated");
        }
    } else if (m->kind == EVT_IP && state == RADIO_ADDRESS) {
        state = RADIO_CONNECTED;
        net_event event = {.kind = NET_EVENT_CONNECTED, .generation = active_generation,
                           .ipv4 = m->ipv4};
        if (xQueueSend(events, &event, 0) != pdTRUE) ESP_LOGE("net", "Event queue full");
        ESP_LOGI("net", "Address acquired");
    } else if (m->kind == EVT_LOST &&
               (state == RADIO_CONNECTED || (state == RADIO_SCANNING && scanning_online))) {
        emit(NET_EVENT_FAILED, active_generation, WIFI_NO_ADDRESS);
        if (state == RADIO_SCANNING) {
            scanning_online = 0;
            (void)esp_wifi_disconnect();
        } else {
            begin_disconnect();
        }
    }
}

static void check_deadline(void)
{
    int64_t now = esp_timer_get_time();
    if (state == RADIO_SCANNING && has_pending && now >= deadline) {
        if (verifying_open) {
            discard(&verification);
            verifying_open = 0;
        }
        state = scanning_online ? RADIO_CONNECTED : RADIO_IDLE;
        if (associated && pending.kind != CMD_SCAN && !pending.reason) begin_disconnect();
        else start_pending();
    } else if (state == RADIO_SCANNING && !has_pending && now >= deadline) {
        if (verifying_open) {
            emit(NET_EVENT_FAILED, verification.generation, WIFI_TIMEOUT);
            discard(&verification);
            verifying_open = 0;
        } else {
            emit(NET_EVENT_SCAN, scan_generation, WIFI_TIMEOUT);
        }
        pending.kind = CMD_STOP;
        pending.reason = 1;
        has_pending = 1;
        (void)esp_wifi_scan_stop();
        deadline = now + US_SECOND;
    } else if (state == RADIO_DISCONNECTING && now >= deadline) {
        associated = 0;
        state = RADIO_IDLE;
        start_pending();
    } else if ((state == RADIO_CONNECTING || state == RADIO_ADDRESS) && now >= deadline) {
        wifi_error error = state == RADIO_ADDRESS ? WIFI_NO_ADDRESS :
                           has_error ? last_error : WIFI_TIMEOUT;
        emit(NET_EVENT_FAILED, active_generation, error);
        begin_disconnect();
    }
}

static void driver_task(void *arg)
{
    (void)arg;
    wifi_init_config_t config = WIFI_INIT_CONFIG_DEFAULT();
    config.nvs_enable = 0;
    esp_err_t error = esp_wifi_init(&config);
    if (error == ESP_OK) error = esp_wifi_set_storage(WIFI_STORAGE_RAM);
    if (error == ESP_OK) error = esp_wifi_set_mode(WIFI_MODE_STA);
    if (error == ESP_OK) error = esp_wifi_start();
    if (error == ESP_OK) error = esp_wifi_set_ps(WIFI_PS_NONE);
    if (error == ESP_OK) {
        power_board_init();
    }
    if (error != ESP_OK) ESP_LOGE("net", "Radio initialization failed: %d", (int)error);
    for (;;) {
        message m = {0};
        if (xQueueReceive(commands, &m, pdMS_TO_TICKS(50)) == pdTRUE) {
            if (m.kind <= CMD_STOP) {
                if (error == ESP_OK) handle_command(&m);
                else if (m.kind == CMD_CONNECT) emit(NET_EVENT_FAILED, m.generation, WIFI_TIMEOUT);
                else if (m.kind == CMD_SCAN) {
                    portENTER_CRITICAL(&scan_lock);
                    scan_count = 0;
                    portEXIT_CRITICAL(&scan_lock);
                    emit(NET_EVENT_SCAN, m.generation, WIFI_TIMEOUT);
                }
            } else if (error == ESP_OK) {
                handle_event(&m);
            }
            discard(&m);
        }
        check_deadline();
    }
}

esp_err_t wifi_driver_init(void)
{
    esp_log_level_set("wifi", ESP_LOG_NONE);
    esp_log_level_set("wpa", ESP_LOG_NONE);
    esp_log_level_set("net80211", ESP_LOG_NONE);
    esp_log_level_set("esp_netif_handlers", ESP_LOG_NONE);
    commands = xQueueCreate(64, sizeof(message));
    events = xQueueCreate(64, sizeof(net_event));
    if (!commands || !events) return ESP_ERR_NO_MEM;
    esp_err_t error = esp_netif_init();
    if (error != ESP_OK) return error;
    error = esp_event_loop_create_default();
    if (error != ESP_OK) return error;
    station = esp_netif_create_default_wifi_sta();
    if (!station) return ESP_ERR_NO_MEM;
    error = esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, event_handler, NULL);
    if (error != ESP_OK) return error;
    error = esp_event_handler_register(IP_EVENT, ESP_EVENT_ANY_ID, event_handler, NULL);
    if (error != ESP_OK) return error;
    if (xTaskCreate(driver_task, "wifi_driver", 8192, NULL, 5, NULL) != pdPASS) {
        return ESP_ERR_NO_MEM;
    }
    return ESP_OK;
}

void wifi_driver_scan(uint32_t request)
{
    message m = {.kind = CMD_SCAN, .generation = request};
    post(&m);
}

size_t wifi_driver_scan_copy(wifi_ap *out, size_t max)
{
    portENTER_CRITICAL(&scan_lock);
    size_t count = scan_count < max ? scan_count : max;
    memcpy(out, scan_results, count * sizeof *out);
    portEXIT_CRITICAL(&scan_lock);
    return count;
}

void wifi_driver_connect(const wifi_credentials *c, uint32_t generation, int setup_attempt)
{
    (void)setup_attempt;
    message m = {.kind = CMD_CONNECT, .generation = generation};
    m.credentials = malloc(sizeof *m.credentials);
    if (!m.credentials) {
        emit(NET_EVENT_FAILED, generation, WIFI_TIMEOUT);
        return;
    }
    *m.credentials = *c;
    post(&m);
}

void wifi_driver_stop(void)
{
    message m = {.kind = CMD_STOP};
    post(&m);
}

int wifi_driver_poll(net_event *event)
{
    return xQueueReceive(events, event, 0) == pdTRUE;
}
